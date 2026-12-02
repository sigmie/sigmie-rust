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
    assert_eq!(result["template"]["mappings"]["properties"]["author"]["type"], "text");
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

    let legacy = Analysis::from_raw(json!({"analyzer":{"legacy":{
        "tokenizer":"standard","filter":[
            "autocomplete_english_lowercase","autocomplete_english_stopwords","autocomplete_english_stemmer"
        ]
    }}}))
    .unwrap()
    .to_raw();
    let filters: Vec<_> = legacy["analyzer"]["legacy"]["filter"]
        .as_array()
        .unwrap()
        .iter()
        .map(|name| legacy["filter"][name.as_str().unwrap()].clone())
        .collect();
    let result: Value = client
        .post(format!("{endpoint}/_analyze"))
        .json(&json!({"tokenizer":"standard","filter":filters,"text":"THE running"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tokens = result["tokens"].as_array().expect("legacy filter tokens");
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0]["token"], "run");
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
        Field::new("Straße", "boolean"),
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
    for (input, lowercase, params) in [
        ("", "", json!({})),
        (
            "enaBLED",
            "enabled",
            json!({"query_string":"enaBLED","filters":[],"size":0,"sort":"author","facets":{}}),
        ),
        (
            "Mixed \"Quoted\" Path",
            "mixed \"quoted\" path",
            json!({"query_string":"Mixed \"Quoted\" Path","sort":[]}),
        ),
        ("STRASSE", "strasse", json!({"query_string":"STRASSE"})),
        ("/İ/ΟΣ", "/i/οσ", json!({"query_string":"/İ/ΟΣ","sort":[]})),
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
        assert_eq!(result["_source"], json!(["@size(7)@endsize", "{{literal}}"]));
        let must = &result["query"]["bool"]["must"];
        assert_eq!(must[2]["bool"]["filter"][0]["term"]["raw"], "{{untouched}}");
        if input.is_empty() {
            assert_eq!(must[1]["bool"]["should"], sigmie::search::query::match_all());
            assert!(must[0].to_string().contains("{{literal}}"));
        } else if input == "enaBLED" {
            assert_eq!(result["size"], 0);
            assert_eq!(result["sort"], json!(["author"]));
            assert_eq!(result["aggs"], json!({}));
            assert_eq!(must[0]["bool"]["filter"], json!([]));
            let clauses = must[1]["bool"]["should"].as_array().unwrap();
            assert!(clauses.contains(&json!({"term":{"enabled":{"boost":1,"value":true}}})));
        } else if input == "STRASSE" {
            let clauses = must[1]["bool"]["should"].as_array().unwrap();
            assert!(clauses.contains(&json!({"term":{"Straße":{"boost":1,"value":true}}})));
        } else {
            assert_eq!(result["sort"], json!([]));
            let clauses = must[1]["bool"]["should"].as_array().unwrap();
            assert!(clauses.iter().any(|q| q["match"]["author"]["query"] == input));
            assert!(clauses.iter().any(|q| q["prefix"]["path"]["value"] == lowercase));
        }
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
async fn restore_engine_analysis_settings() {
    let endpoint = endpoint();
    let client = reqwest::Client::new();
    let fixture: Vec<Value> = serde_json::from_str(include_str!("../parity/search/stored-analysis.json")).unwrap();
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
            let normalized = |v: &Value| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
            if normalized(&got[k]) != normalized(v) {
                failures.push(format!("{} {} expected {}, got {}", row["case"], k, v, got[k]));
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
        Field::container("variants", "nested", Properties::new([Field::new("color", "keyword")])),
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
    let cleanup = client.clone();
    let fixture_name = index.clone();
    let checks = tokio::spawn(async move {
        let docs = client.collection(&index);
        docs.merge(&[
            Document::new(json!({"title":"Desk lamp","sku":"id-65537","brand":"one","stock":12,"variants":[{"color":"blue"},{"color":"red"}]})).with_id("1..9"),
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
        assert_eq!(result["hits"][0]["_id"], "1..9");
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
        assert_eq!(groups["selected"][0]["_id"], "1..9");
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
        assert_eq!(result["hits"][0]["_id"], "1..9");
        large.filters = "_id:1..9".into();
        let result = large.execute(&client, &index).await.unwrap();
        assert_eq!(result["total"], 1);
        assert_eq!(result["hits"][0]["_id"], "1..9");
    }).await;
    cleanup.delete_index(&fixture_name).await.unwrap();
    checks.unwrap();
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
        ("token_limit_name", json!({"type":"limit","max_token_count":5})),
        (
            "keywords_marker",
            json!({"type":"keyword_marker","keywords":["foo","bar"]}),
        ),
        ("20_char_truncate", json!({"type":"truncate","length":20})),
        ("unique_filter", json!({"type":"unique","only_on_same_position":true})),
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
    assert_eq!(stored["analyzer"]["default"]["filter"], json!(names), "{raw}");
    for (name, def) in filters {
        let got = &stored["filter"][name];
        for (k, v) in def.as_object().unwrap() {
            let normalized = |v: &Value| v.as_str().map(str::to_owned).unwrap_or_else(|| v.to_string());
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
    } else {
        Engine::Elasticsearch
    };
    let client = Client::new(&endpoint(), engine)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let prefix = format!("sigmie-lazy-{}-{nonce}", std::process::id());
    let first = format!("{prefix}-first");
    let second = format!("{prefix}-second");
    let mut created = Vec::new();
    let result = async {
        for (index, names) in [(&first, vec!["Charlie", "Alice", "Bob"]), (&second, vec!["Gamma"])] {
            client
                .create_index(
                    index,
                    &json!({"number_of_replicas":0}),
                    &json!({"properties":{"name":{"type":"keyword"}}}),
                )
                .await?;
            created.push(index);
            let docs: Vec<_> = names
                .into_iter()
                .map(|name| Document::new(json!({"name":name,"_embeddings":{"vec":[1.,0.,0.]}})).with_id(name))
                .collect();
            client
                .collection(index)
                .with_refresh(Refresh::Immediate)
                .merge(&docs)
                .await?;
        }
        let props = Properties::new([Field::new("name", "keyword")]);
        let mut keywords = Search::new(&props);
        keywords.sort = "name:desc".into();
        let mut by_name = sigmie::search::query::Request::new();
        by_name.set("sort", json!({"name":"desc"}));
        let mut direct = MultiSearch::new();
        direct
            .query(&second, "first", &by_name)
            .query(&first, "second", &by_name);
        let mut cursor = direct.lazy(&client);
        let mut paged = Vec::new();
        while let Some(hit) = cursor.next_hit().await? {
            paged.push(hit.document.id.unwrap());
        }
        assert_eq!(paged, ["Gamma", "Charlie", "Bob", "Alice"]);

        let params = sigmie::search::FormatterParameters {
            queries: vec!["Alice".into()],
            filters: "name:'Alice'".into(),
            sort: "name:desc".into(),
            facets: "name".into(),
            size: 1,
            meta: json!({"scenario":"formatter-parameters"}),
            ..Default::default()
        };
        let mut mixed = MultiSearch::new();
        let mut gamma = Search::new(&props);
        gamma.query("Gamma");
        mixed
            .add(&first, "filtered", params.search(&props))
            .add(&second, "keyword", gamma)
            .query(&first, "all", &by_name)
            .raw(&first, "none", json!({"query":{"match_none":{}}}));
        let batch_results = mixed.execute(&client).await?;
        let results = batch_results.entries();
        assert_eq!(params.to_raw()["meta"], json!({"scenario":"formatter-parameters"}));
        assert_eq!(results[0].value()["hits"][0]["_id"], "Alice");
        assert_eq!(results[0].value()["total"], 1);
        assert!(
            results[0].value()["facets"]["name"]
                .as_object()
                .is_some_and(|counts| counts.values().any(|count| count == 1))
        );
        assert_eq!(results[1].value()["hits"][0]["_id"], "Gamma");
        assert_eq!(results[2].value()["hits"]["total"]["value"], 3);
        assert_eq!(results[3].value()["hits"]["total"]["value"], 0);

        let mut batch = MultiSearch::new();
        batch
            .add(&second, "second", Search::new(&props))
            .add(&first, "first", keywords)
            .raw(&first, "sorted", json!({"sort":[{"name":"asc"}],"size":1}));
        let mut cursor = batch.lazy(&client);
        let mut ids = Vec::new();
        while let Some(hit) = cursor.next_hit().await? {
            ids.push(hit.raw["_id"].clone());
        }
        let expected = json!(["Gamma", "Charlie", "Bob", "Alice", "Alice", "Bob", "Charlie"]);
        assert_eq!(json!(ids), expected);
        let mut seen = Vec::new();
        batch.each(&client, |hit| seen.push(hit.raw["_id"].clone())).await?;
        assert_eq!(json!(seen), expected);

        let no_schema = Properties::default();
        let hidden = Search::new(&no_schema);
        let mut visible = hidden.clone();
        visible.retrieve_embeddings = true;
        let mut privacy = MultiSearch::new();
        privacy
            .add(&second, "default", hidden)
            .add(&second, "explicit", visible)
            .raw(&second, "raw", json!({}));
        let eager = privacy.execute(&client).await?;
        let mut cursor = privacy.lazy(&client);
        for (i, should_have_vectors) in [false, true, true].into_iter().enumerate() {
            let hit = cursor.next_hit().await?.unwrap();
            assert_eq!(hit.document.source.get("_embeddings").is_some(), should_have_vectors);
            assert_eq!(hit.raw["_source"], hit.document.source);
            assert_eq!(eager.hits()[i]["_source"], hit.document.source);
        }
        assert!(cursor.next_hit().await?.is_none());

        batch.raw(&format!("{prefix}-absent"), "missing", json!({}));
        let mut cursor = batch.lazy(&client);
        assert_eq!(cursor.next_hit().await?.unwrap().raw["_id"], "Gamma");
        cursor.close().await?;
        assert!(cursor.next_hit().await?.is_none());

        let mut failing = MultiSearch::new();
        failing
            .raw(&format!("{prefix}-absent"), "missing", json!({}))
            .raw(&first, "later", json!({}));
        let mut cursor = failing.lazy(&client);
        assert!(cursor.next_hit().await.is_err());
        assert!(cursor.next_hit().await?.is_none());
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    for index in created {
        client.delete_index(index).await?;
    }
    result
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP MultiSearchTest::legacy_multisearch_formatter_formats_elasticsearch_responses
async fn formats_existing_multi_search_engine_response() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        engine::{Client, Document, Engine, MultiSearchRequest, Refresh},
        search::{MultiSearch, Search},
    };
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() {
        Engine::OpenSearch
    } else {
        Engine::Elasticsearch
    };
    let client = Client::new(&endpoint(), engine)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-format-{}-{nonce}", std::process::id());
    client
        .create_index(
            &index,
            &json!({"number_of_replicas":0}),
            &json!({"properties":{"name":{"type":"text"}}}),
        )
        .await?;
    let result = async {
        let docs = ["Mickey", "Donald"].map(|name| Document::new(json!({"name":name})).with_id(name));
        client
            .collection(&index)
            .with_refresh(Refresh::Immediate)
            .merge(&docs)
            .await?;
        let props = Properties::new([Field::new("name", "text")]);
        let mut search = Search::new(&props);
        search.query("Mickey");
        search.size = 1;
        let query = json!({"query":{"match_all":{}}});
        let bodies = [
            MultiSearchRequest::new(&index, search.build(false)?.value),
            MultiSearchRequest::new(&index, query.clone()),
        ];
        let responses: Vec<_> = client
            .multi_search(&bodies)
            .await?
            .into_iter()
            .map(|r| r.into_raw())
            .collect();
        let mut batch = MultiSearch::new();
        batch.add(&index, "keyword", search).raw(&index, "all", query);
        let formatted = batch.format_php_response(engine, &json!({"responses":responses}))?;
        let all = formatted.entries()[1].value();
        assert_eq!(formatted.entries()[0].value()["hits"][0]["_source"]["name"], "Mickey");
        assert_eq!(all["total"], 2);
        assert_eq!(all["timed_out"], false);
        assert_eq!(all["hits"].as_array().unwrap().len(), 2);
        assert!(formatted.entries().get(2).is_none());
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    client.delete_index(&index).await?;
    result
}

#[tokio::test]
#[ignore = "requires a disposable instance for stored template execution"]
// PHP TemplateTest::saved_template_can_return_no_results_for_empty_queries
// PHP TemplateTest::saved_template_without_search_fields_returns_no_elasticsearch_hits
// PHP TemplateTest::test_template_respects_disabled_keyword_search
// PHP TemplateTest::test_disabled_filter_and_sort_overrides_keep_the_configured_defaults
// PHP TemplateTest::test_hybrid_template_keeps_low_scoring_keyword_hits_by_default
// PHP TemplateTest::test_blank_template_embedding_uses_the_empty_query_fallback
// PHP TemplateTest::test_saved_semantic_template_searches_by_a_numeric_embedding
// PHP TemplateTest::test_saved_semantic_template_keeps_candidates_for_its_default_offset
// PHP TemplateTest::test_saved_semantic_template_accepts_an_embedding_without_a_query_string
// PHP TemplateTest::saved_semantic_template_runs_against_elasticsearch_hits
// PHP SearchCorrectnessTest::test_template_filters_vector_candidates_before_ranking
// PHP SearchCorrectnessTest::test_semantic_template_neighbors_cover_runtime_pages
// PHP SearchCorrectnessTest::test_nested_vector_template_scores_each_matching_vector
// PHP SearchCorrectnessTest::test_template_weights_vector_matches
// PHP SearchCorrectnessTest::test_a_semantic_template_respects_explicit_zero_min_score
async fn execute_stored_hybrid_template() {
    use sigmie::SigmieIndex;
    use sigmie::engine::{Client, Document, Engine};
    use sigmie::search::{SearchTemplate, query};
    use sigmie::semantic::{SemanticField, VectorField};
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() {
        Engine::OpenSearch
    } else {
        Engine::Elasticsearch
    };
    let client = Client::new(&endpoint(), engine).unwrap();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let index = format!("sigmie-hybrid-template-{}-{stamp}", std::process::id());
    let request = |params| json!({"id":index, "params": SearchTemplate::params(params).unwrap()});

    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("category", "case_sensitive_keyword"),
        Field::new("visible", "boolean"),
    ]);
    let title = SemanticField::new(
        "title",
        [
            VectorField::accuracy(1, 4).unwrap(),
            VectorField::accuracy(7, 3).unwrap(),
        ],
    );
    let approximate = title.vectors[0].name(&title.kind);
    let exact = title.vectors[1].name(&title.kind);
    let mut owner = SigmieIndex::new(client.clone(), &index, props)
        .unwrap()
        .with_semantic_fields([title]);
    owner.replicas = 0;
    let definition = owner.definition().unwrap();
    client
        .create_index(&index, &json!(definition.settings()), definition.mappings())
        .await
        .unwrap();
    let collection = client.collection(&index);
    let document = |id, title, category, visible, vector: &[i32], samples: Value| {
        Document::new(json!({"title":title,"category":category,"visible":visible,
            "_embeddings":{"title":{&approximate:vector,&exact:samples}}}))
        .with_id(id)
    };
    collection
        .merge(&[
            document(
                "first",
                "Atlas guide",
                "book",
                true,
                &[1, 0, 0, 0],
                json!([{"vector":[1,0,0]},{"vector":[0,1,0]}]),
            ),
            document(
                "second",
                "Other notes",
                "book",
                true,
                &[0, 1, 0, 0],
                json!([{"vector":[-1,0,0]}]),
            ),
            document("outside", "Outside category", "other", true, &[1, 0, 0, 0], json!([])),
            document("hidden", "Hidden document", "book", false, &[1, 0, 0, 0], json!([])),
        ])
        .await
        .unwrap();
    collection.refresh().await.unwrap();

    let mut template = owner.search_template();
    template.search.fields = Some(vec!["title".into()]);
    template.search.filters = "category:book".into();
    template.search.highlighting(&["title"], "<em>", "</em>");
    template.search.filter_clauses.push(query::term("visible", true));
    template.semantic_threshold = 0.9;
    let stored = template.save(owner.client(), &index).await.unwrap();
    let hits = |params| {
        let (stored, index) = (&stored, &index);
        async move {
            stored
                .run(index, params)
                .await
                .unwrap()
                .hits()
                .unwrap()
                .into_iter()
                .map(|hit| hit.document.id.unwrap())
                .collect::<Vec<_>>()
        }
    };

    let vector = json!({"_embeddings_title":[1,0,0,0],"query_string":"nomatch"});
    assert_eq!(hits(vector.clone()).await, ["first"]);
    let highlighted = client
        .search_template(
            &index,
            &request(json!({"query_string":"Atlas","_embeddings_title":[1,0,0,0]})),
        )
        .await
        .unwrap();
    assert_eq!(
        highlighted.raw()["hits"]["hits"][0]["highlight"]["title"],
        json!(["<em>Atlas</em> guide"])
    );
    assert!(
        hits(json!({"_embeddings_title":[1,0],"query_string":"nomatch"}))
            .await
            .is_empty()
    );
    assert_eq!(hits(json!({"_embeddings_title":[1,0,0]})).await, ["first"]);
    let rendered = stored.render(vector.clone()).await.unwrap().unwrap();
    let must = &rendered["query"]["bool"]["must"];
    let score = &must[1]["bool"]["should"][0]["function_score"];
    assert_eq!(score["boost_mode"], "replace");
    let knn = &score["query"]["bool"]["should"][0]["bool"]["should"][0]["knn"];
    let knn = if engine == Engine::OpenSearch {
        &knn[format!("_embeddings.title.{approximate}")]
    } else {
        knn
    };
    assert_eq!(knn["k"], 10_000);
    assert_eq!(knn["filter"]["bool"]["must"], json!([must[0], must[2]]));
    assert!(!must.to_string().contains(&exact));
    let override_filter = json!({"_embeddings_title":[1,0,0,0],"filters":{"term":{"category":"other"}}});
    assert_eq!(hits(override_filter.clone()).await, ["outside"]);
    assert_eq!(hits(json!({"_embeddings_title":[1,0,0,0],"filters":[]})).await.len(), 2);

    template.semantic_threshold = 0.01;
    client
        .put_search_script(&index, &template.stored_script().unwrap())
        .await
        .unwrap();
    assert_eq!(hits(json!({})).await.len(), 2);
    assert_eq!(hits(json!({"_embeddings_title":" \t"})).await.len(), 2);
    assert_eq!(hits(json!({"_embeddings_title":"Atlas"})).await, ["first"]);
    assert_eq!(
        hits(json!({"query_string":"guide","_embeddings_title":"\"Atlas guide\""})).await,
        ["first"]
    );

    template.search.no_keyword_search = true;
    template.search.offset(1).size = 1;
    client
        .put_search_script(&index, &template.stored_script().unwrap())
        .await
        .unwrap();
    assert_eq!(hits(json!({"_embeddings_title":[1,0,0,0]})).await, ["second"]);
    assert!(hits(json!({"from":0,"query_string":"Atlas"})).await.is_empty());

    template.search.no_keyword_search = false;
    template.search.offset(0);
    template.search.weights.insert("title".into(), 0.001);
    client
        .put_search_script(&index, &template.stored_script().unwrap())
        .await
        .unwrap();
    let query = json!({"query_string":"Atlas"});
    let weak = client
        .search_template(&index, &request(query))
        .await
        .unwrap()
        .hits()
        .unwrap();
    assert_eq!(weak[0].document.id.as_deref(), Some("first"));
    assert!(weak[0].score.unwrap() < 0.01);
    assert!(hits(json!({"query_string":"Atlas","minscore":0.01})).await.is_empty());
    let rendered = client.render_template(&request(vector.clone())).await.unwrap();
    let knn = &rendered["template_output"]["query"]["bool"]["must"][1]["bool"]["should"][0]["function_score"]["query"]
        ["bool"]["should"][0]["bool"]["should"][0]["knn"];
    let boost = if engine == Engine::OpenSearch {
        &knn[format!("_embeddings.title.{approximate}")]["boost"]
    } else {
        &knn["boost"]
    };
    assert_eq!(boost, 0.001);
    template.search.min_score = 0.01;
    client
        .put_search_script(&index, &template.stored_script().unwrap())
        .await
        .unwrap();
    assert!(hits(json!({"query_string":"Atlas"})).await.is_empty());
    assert_eq!(hits(json!({"query_string":"Atlas","minscore":0})).await, ["first"]);

    template.search.min_score = 0.0;
    template.search.weights.clear();
    template.search.no_results_on_empty = true;
    template.search.sort = "category:asc".into();
    template.filterable = false;
    template.sortable = false;
    client
        .put_search_script(&index, &template.stored_script().unwrap())
        .await
        .unwrap();
    assert!(hits(json!({"query_string":"  "})).await.is_empty());
    assert_eq!(hits(override_filter).await, ["first"]);
    let params = json!({"_embeddings_title":[1,0,0,0],"sort":[{"category":"desc"}]});
    let rendered = client.render_template(&request(params)).await.unwrap();
    assert_eq!(rendered["template_output"]["sort"], json!([{"category":"asc"}]));
    template.search.fields = Some(vec![]);
    client
        .put_search_script(&index, &template.stored_script().unwrap())
        .await
        .unwrap();
    assert!(
        hits(json!({"query_string":"Atlas","_embeddings_title":[1,0,0,0]}))
            .await
            .is_empty()
    );

    client.delete_search_script(&index).await.unwrap();
    client.delete_index(&index).await.unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable instance for template rendering"]
// PHP TemplateTest::test_nested_and_flat_semantic_field_parameters_are_distinct
// PHP TemplateTest::test_template_parameter_for_field_with_a_plus_sign
// PHP TemplateTest::test_semantic_template_searches_only_selected_fields
// PHP TemplateTest::test_semantic_template_without_semantic_fields_keeps_keyword_matching
// PHP TemplateTest::test_template_without_semantic_fields_still_requires_a_keyword_match
// PHP SearchCorrectnessTest::test_template_semantic_search_respects_the_field_scope
// PHP SearchCorrectnessTest::test_template_text_embedding_searches_in_the_field_nested_scope
// PHP SearchCorrectnessTest::test_template_text_embedding_fallback_uses_the_mapped_query
// PHP SearchCorrectnessTest::test_semantic_template_interpolates_unicode_text
async fn render_scoped_hybrid_template() {
    use sigmie::engine::{Client, Engine};
    use sigmie::search::{Search, SearchTemplate, query};
    use sigmie::semantic::{SemanticField, VectorField};
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() {
        Engine::OpenSearch
    } else {
        Engine::Elasticsearch
    };
    let client = Client::new(&endpoint(), engine).unwrap();
    let props = Properties::new([
        Field::new("authorname", "text"),
        Field::new("title+subtitle", "text"),
        Field::container(
            "author",
            "nested",
            Properties::new([Field::new("name", "text").with_queries(|_, path, text| {
                vec![
                    query::prefix(&format!("{path}.raw"), text.to_lowercase()),
                    json!({"terms":{format!("{path}.raw"):[text, "{{literal}}"]}}),
                ]
            })]),
        ),
        Field::new("東京", "text"),
        Field::new("ignored", "text"),
        Field::new("plain", "text"),
    ]);
    let mut template = SearchTemplate::new(Search::new(&props));
    template.search.engine = engine;
    let selected = ["authorname", "author.name", "title+subtitle", "東京"];
    template.search.fields = Some(selected.iter().map(|name| name.to_string()).collect());
    template.search.highlighting(&["authorname"], "<em>", "</em>");
    template.semantic_fields = selected
        .into_iter()
        .chain(["ignored"])
        .map(|name| SemanticField::new(name, [VectorField::accuracy(1, 4).unwrap()]))
        .collect();
    let source = template.source().unwrap();
    assert!(!source.contains("_embeddings_ignored"));
    let params = SearchTemplate::params(json!({
        "query_string":"words", "_embeddings_ignored":"excluded",
        "_embeddings_authorname":"flat", "_embeddings_author%2Ename":"NÉSTED",
        "_embeddings_title+subtitle":"with plus", "_embeddings_東京":"本 \"東京\""
    }))
    .unwrap();
    let result = client
        .render_template(&json!({"source":source,"params":params}))
        .await
        .unwrap();
    assert_eq!(
        result["template_output"]["highlight"]["fields"]["authorname"]["type"],
        if engine == Engine::Elasticsearch {
            "unified"
        } else {
            "plain"
        }
    );
    let alternatives = &result["template_output"]["query"]["bool"]["must"][1]["bool"]["should"][0]["function_score"]["query"]
        ["bool"]["should"];
    assert_eq!(alternatives.as_array().unwrap().len(), 4);
    let first = |i: usize| &alternatives[i]["bool"]["should"][0];
    assert_eq!(first(0)["match"]["authorname"]["query"], "flat");
    assert_eq!(first(1)["nested"]["path"], "author");
    assert_eq!(
        first(1)["nested"]["query"]["prefix"]["author.name.raw"]["value"],
        "nésted"
    );
    let custom = &alternatives[1]["bool"]["should"][1]["nested"]["query"]["terms"]["author.name.raw"];
    assert_eq!(custom, &json!(["NÉSTED", "{{literal}}"]));
    assert_eq!(first(2)["match"]["title+subtitle"]["query"], "with plus");
    assert_eq!(first(3)["match"]["東京"]["query"], "本 \"東京\"");

    template.search.fields = Some(vec!["plain".into()]);
    let result = client
        .render_template(&json!({"source":template.source().unwrap(),"params":params}))
        .await
        .unwrap();
    let clauses = &result["template_output"]["query"]["bool"]["must"][1]["bool"]["should"];
    assert_eq!(
        result["template_output"]["highlight"]["fields"]["authorname"]["type"],
        "plain"
    );
    assert_eq!(clauses.as_array().unwrap().len(), 1);
    assert_eq!(clauses[0]["match"]["plain"]["query"], "words");
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP TemplateTest::test_template_highlights_requested_fields_with_custom_tags
// PHP TemplateTest::test_template_highlighting_accepts_a_list_of_attributes
// PHP TemplateTest::saved_template_highlights_elasticsearch_hits
// PHP TemplateTest::saved_template_returns_elasticsearch_completion_suggestions
// PHP TemplateTest::test_empty_sort_and_facet_named_is_empty_render_as_supplied
// PHP TemplateTest::search_template_api_call_returns_elasticsearch_hits
// PHP TemplateTest::missing_saved_template_returns_null_or_false_from_elasticsearch
// PHP TemplateTest::test_saved_template_runs_with_empty_facets
// PHP TemplateTest::test_fixed_query_clauses_keep_literal_template_syntax
// PHP TemplateTest::test_disabled_keyword_search_omits_template_text_matches
async fn stored_template_lifecycle_and_literal_filters() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        engine::{Client, Document, Engine, Refresh},
        search::{Search, SearchTemplate},
    };
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() {
        Engine::OpenSearch
    } else {
        Engine::Elasticsearch
    };
    let client = Client::new(&endpoint(), engine)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-template-lifecycle-{}-{stamp}", std::process::id());
    let saved = client.stored_template(&index);
    assert!(saved.source().await?.is_none());
    assert!(saved.render(json!({})).await?.is_none());
    assert!(!saved.delete().await?);
    let literal = "@size(1)@endsize";
    client.create_index(&index,&json!({"number_of_replicas":0}),&json!({"properties":{
        "label":{"type":"keyword"},"title":{"type":"text"},"autocomplete":{"type":"completion"},literal:{"type":"text"}}})).await?;
    let result = async {
        let props = Properties::new([
            Field::new("label", "case_sensitive_keyword"),
            Field::new(literal, "text"),
        ]);
        let mut template = SearchTemplate::new(Search::new(&props));
        template.save(&client, &index).await?;
        assert_eq!(saved.run(&index, json!({})).await?.total().unwrap().value, 0);
        template.search.facets = "label".into();
        template.save(&client, &index).await?;
        assert!(
            saved.run(&index, json!({})).await?.raw()["aggregations"]
                .get("label")
                .is_some()
        );
        assert!(
            saved.run(&index, json!({"facets":[]})).await?.raw()["aggregations"]
                .get("label")
                .is_none()
        );
        let docs = [("braces", "{{label}}"), ("marker", literal), ("other", "other")]
            .map(|(id, label)| Document::new(json!({"label":label,literal:"kept"})).with_id(id));
        client
            .collection(&index)
            .with_refresh(Refresh::Immediate)
            .merge(&docs)
            .await?;
        template.search.retrieve = Some(vec![literal.into()]);
        template
            .search
            .filter_clauses
            .push(json!({"terms":{"label":["{{label}}",literal]}}));
        template.save(&client, &index).await?;
        assert_eq!(saved.source().await?.unwrap(), template.source()?);
        let response = saved.run(&index, json!({"label":"other"})).await?;
        let hits = response.hits()?;
        let mut ids = Vec::new();
        for hit in hits {
            assert_eq!(hit.document.source, json!({literal:"kept"}));
            ids.push(hit.document.id.unwrap());
        }
        ids.sort();
        assert_eq!(ids, ["braces", "marker"]);
        let facets = json!({"isEmpty":{"max":{"field":"price"}}});
        let rendered = saved.render(json!({"sort":[],"facets":facets})).await?.unwrap();
        assert_eq!(rendered["sort"], json!([]));
        assert_eq!(rendered["aggs"], facets);
        template.search.no_keyword_search = true;
        template.save(&client, &index).await?;
        assert!(
            saved
                .render(json!({"query_string":"star"}))
                .await?
                .unwrap()
                .pointer("/query/bool/must/1/bool/should/0/match_none")
                .is_some()
        );
        let props = Properties::new([Field::new("title", "text"), Field::new("autocomplete", "completion")]);
        let documents = [
            ("matching", "Search Template Guide", "Star Wars"),
            ("missing", "Other Topic", "Star Trek"),
            ("search-guide", "Search Guide", "Dune"),
        ]
        .map(|(id, title, suggestion)| Document::new(json!({"title":title,"autocomplete":suggestion})).with_id(id));
        client
            .collection(&index)
            .with_refresh(Refresh::Immediate)
            .merge(&documents)
            .await?;
        let mut template = SearchTemplate::new(Search::new(&props));
        template.search.fields = Some(vec!["title".into()]);
        template.search.highlighting(&["title"], "<mark>", "</mark>");
        template.save(&client, &index).await?;
        let highlight = &saved.render(json!({"query_string":"guide"})).await?.unwrap()["highlight"]["fields"]["title"];
        assert_eq!(highlight["pre_tags"], json!(["<mark>"]));
        assert_eq!(highlight["post_tags"], json!(["</mark>"]));
        let result = saved.run(&index, json!({"query_string":"Template"})).await?;
        assert_eq!(result.hits()?[0].raw["_id"], "matching");
        template.search.highlighting(&["title"], "<em>", "</em>");
        template.save(&client, &index).await?;
        let hits = saved.run(&index, json!({"query_string":"Search"})).await?.hits()?;
        let guide = hits.iter().find(|h| h.raw["_id"] == "search-guide").unwrap();
        assert_eq!(guide.highlight["title"][0], "<em>Search</em> Guide");
        template.search.fields = Some(vec![]);
        template.search.autocomplete_prefix = Some(String::new());
        template.search.autocomplete_fuzzy = (2, 1);
        template.search.autocomplete_size = 2;
        template.save(&client, &index).await?;
        let result = saved.run(&index, json!({"query_string":"Sta"})).await?;
        let suggestions = result.raw()["suggest"]["autocompletion"][0]["options"]
            .as_array()
            .unwrap();
        assert_eq!(
            suggestions
                .iter()
                .map(|s| s["text"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["Star Trek", "Star Wars"]
        );
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    let deleted = saved.delete().await;
    client.delete_index(&index).await?;
    assert!(deleted?);
    result
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP TemplateTest::saved_template_matches_nested_elasticsearch_documents
// PHP TemplateTest::saved_template_runs_against_elasticsearch_with_default_filters_sort_and_facets
// PHP TemplateTest::test_template_applies_the_mapped_boost_to_hit_scores
async fn stored_template_defaults_nested_matches_and_boosts() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::{
        engine::{Client, Document, Engine, Refresh},
        search::{Search, SearchTemplate},
    };
    let engine = if std::env::var_os("SIGMIE_TEST_OPENSEARCH").is_some() {
        Engine::OpenSearch
    } else {
        Engine::Elasticsearch
    };
    let client = Client::new(&endpoint(), engine)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-template-defaults-{}-{stamp}", std::process::id());
    let saved = client.stored_template(&index);
    let nested = Field::container("contact", "nested", Properties::new([Field::new("name", "name")]));
    let props = Properties::new([
        Field::new("name", "name"),
        Field::new("category", "category"),
        Field::new("price", "price"),
        nested.clone(),
        Field::new("priority", "boost"),
    ]);
    let definition = Analysis::default().index_body(&props, 1, 0);
    client
        .create_index(&index, &definition["settings"], &definition["mappings"])
        .await?;
    let result = async {
        let docs = [
            ("budget-laptop", "Budget Laptop", "electronics", 500, "Pluto", 1),
            ("premium-laptop", "Premium Laptop", "electronics", 1500, "Donald", 3),
            ("office-desk", "Office Desk", "furniture", 300, "Donald", 1),
        ]
        .map(|(id, name, category, price, contact, priority)| {
            Document::new(json!({
                "name":name,"category":category,"price":price,"contact":[{"name":contact}],"priority":priority
            }))
            .with_id(id)
        });
        client
            .collection(&index)
            .with_refresh(Refresh::Immediate)
            .merge(&docs)
            .await?;
        let mut template = SearchTemplate::new(Search::new(&props));
        template.search.fields = Some(vec!["name".into()]);
        template.search.filters = "category:'electronics'".into();
        template.search.facets = "category".into();
        template.search.sort = "price:desc".into();
        template.search.size = 2;
        template.save(&client, &index).await?;
        let rendered = saved.render(json!({})).await?.unwrap();
        assert_eq!(rendered["size"], 2);
        assert_eq!(rendered["sort"], json!([{"price":"desc"}]));
        let result = saved.run(&index, json!({})).await?;
        assert_eq!(result.total().unwrap().value, 2);
        let ids: Vec<_> = result.hits()?.into_iter().map(|h| h.document.id.unwrap()).collect();
        assert_eq!(ids, ["premium-laptop", "budget-laptop"]);
        let buckets = &result.raw()["aggregations"]["category"]["category"]["buckets"];
        assert_eq!(buckets[0]["key"], "electronics");
        assert_eq!(buckets[0]["doc_count"], 2);
        let props = Properties::new([nested]);
        let mut template = SearchTemplate::new(Search::new(&props));
        template.search.fields = Some(vec!["contact.name".into()]);
        template.save(&client, &index).await?;
        let hits = saved.run(&index, json!({"query_string":"Pluto"})).await?.hits()?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].raw["_id"], "budget-laptop");
        let boost = Properties::new([Field::new("priority", "boost")]);
        SearchTemplate::new(Search::new(&boost)).save(&client, &index).await?;
        let scores: std::collections::BTreeMap<_, _> = saved
            .run(&index, json!({}))
            .await?
            .hits()?
            .into_iter()
            .map(|hit| (hit.document.id.unwrap(), hit.score.unwrap()))
            .collect();
        assert!(scores["budget-laptop"] > 0.);
        assert!((3. * scores["budget-laptop"] - scores["premium-laptop"]).abs() < 0.0001);
        Ok::<(), Box<dyn std::error::Error>>(())
    }
    .await;
    let deleted = saved.delete().await;
    client.delete_index(&index).await?;
    result?;
    assert!(deleted?);
    assert!(saved.source().await?.is_none());
    Ok(())
}
