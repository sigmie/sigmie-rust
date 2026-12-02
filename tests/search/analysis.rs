use serde_json::{Value, json};
use sigmie::search::{
    Field, Properties,
    analysis::{Analysis, Component, Synonym, list_component, mapping_filter, stemmer_overrides, synonyms},
};

#[test]
// PHP AnalysisAddressedTest::a_missing_analysis_map_is_an_absent_name
// PHP AnalysisAddressedTest::a_numeric_component_name_stays_the_key
// PHP AnalysisAddressedTest::test_adding_numeric_normalizer_preserves_constructor_normalizers
// PHP AnalysisAddressedTest::remove_filter_removes_the_named_filter
fn named_analysis_registry() {
    let mut analysis = Analysis::from_raw(json!({
        "normalizer":{"first":{"type":"custom","filter":["lowercase"]}},
        "filter":{"drop":{"type":"stop","stopwords":["the"]}}
    }))
    .unwrap();
    assert_eq!(analysis.component(Component::Tokenizer, "missing"), None);
    assert_eq!(analysis.component(Component::Analyzer, "missing"), None);
    assert_eq!(analysis.component(Component::CharFilter, "missing"), None);
    analysis.normalizer("0", &[], &["uppercase"]);
    assert_eq!(analysis.to_raw()["normalizer"]["first"]["filter"], json!(["lowercase"]));
    assert_eq!(analysis.to_raw()["normalizer"]["0"]["filter"], json!(["uppercase"]));
    analysis
        .pipeline("numeric")
        .token_filter("1", json!({"type":"lowercase"}))
        .unwrap();
    assert_eq!(
        analysis.component(Component::TokenFilter, "1").unwrap()["type"],
        "lowercase"
    );
    assert_eq!(analysis.component(Component::TokenFilter, "0"), None);
    let collision = analysis
        .pipeline("numeric")
        .token_filter("1", json!({"type":"stop","stopwords":["the"]}))
        .err();
    assert_eq!(collision.as_deref(), Some("Token filter `1` already exists."));
    analysis.analyzer("custom", "standard", &["emoticons"], &["lowercase", "trim"]);
    analysis.normalizer("simple", &["plus"], &["lowercase"]);
    assert!(analysis.remove_stage(Component::Analyzer, "custom", Component::TokenFilter, "trim"));
    assert!(analysis.remove_stage(Component::Analyzer, "custom", Component::CharFilter, "emoticons"));
    assert!(analysis.remove_stage(Component::Normalizer, "simple", Component::TokenFilter, "lowercase"));
    assert!(analysis.remove_stage(Component::Normalizer, "simple", Component::CharFilter, "plus"));
    assert_eq!(analysis.to_raw()["analyzer"]["custom"]["filter"], json!(["lowercase"]));
    assert_eq!(analysis.to_raw()["analyzer"]["custom"]["char_filter"], json!([]));
    assert_eq!(analysis.to_raw()["normalizer"]["simple"]["filter"], json!([]));
    assert_eq!(analysis.to_raw()["normalizer"]["simple"]["char_filter"], json!([]));
    assert!(analysis.component(Component::TokenFilter, "lowercase").is_some());
}

#[test]
// PHP AnalysisAddressedTest::a_constructed_analyzer_list_is_keyed_by_name
// PHP AnalysisAddressedTest::a_created_analyzer_keeps_its_components_when_the_builder_is_reused
// PHP AnalysisAddressedTest::added_tokenizer_is_stored
// PHP AnalysisAddressedTest::adding_a_tokenizer_list_registers_component_names
// PHP AnalysisAddressedTest::an_added_analyzer_keeps_every_filter_name
// PHP AnalysisAddressedTest::repeated_analyzer_additions_keep_named_components_in_order
// PHP AnalysisAddressedTest::test_default_analyzer_configured_through_index_analysis_is_used
// PHP AnalysisAddressedTest::test_default_analyzer_tokenizer_survives_make
// PHP AnalysisAddressedTest::test_make_registers_latest_named_analyzer_dependencies
// PHP AnalysisAddressedTest::test_cloned_analysis_keeps_components_isolated_and_shared_within_the_copy
// PHP AnalysisAddressedTest::test_cloned_normalizer_owns_mutable_stage_settings
// PHP AnalysisAddressedTest::test_contract_cloned_normalizer_owns_its_filter_lists
fn analyzer_pipeline_registry_and_clone() {
    let mut analysis = Analysis::default();
    analysis.analyzer("second", "standard", &["mapping"], &["case"]);
    let mut pipeline = analysis.pipeline("default");
    pipeline.tokenizer("whole", json!({"type":"keyword"}));
    pipeline.char_filter("mapping", mapping_filter(&[("x", "y")])).unwrap();
    pipeline.token_filter("case", json!({"type":"lowercase"})).unwrap();
    pipeline
        .token_filter("omit", json!({"type":"stop","stopwords":["the"]}))
        .unwrap();
    pipeline.token_filter("case", json!({"type":"lowercase"})).unwrap();
    analysis.normalizer("fold", &[], &["case"]);
    analysis.register(
        Component::Tokenizer,
        "path_tokenizer",
        json!({"type":"path_hierarchy","delimiter":"."}),
    );
    analysis.register(Component::Tokenizer, "exact", json!({"type":"keyword"}));
    analysis.register(Component::Tokenizer, "words", json!({"type":"whitespace"}));
    let first = analysis.index_body(&Properties::default(), 1, 0);
    let mut clone = analysis.clone();
    clone
        .pipeline("default")
        .tokenizer("whole", json!({"type":"whitespace"}));
    clone.normalizer("fold", &["mapping"], &["case", "uppercase"]);
    clone.register(Component::TokenFilter, "case", json!({"type":"uppercase"}));
    clone.register(
        Component::TokenFilter,
        "omit",
        json!({"type":"stop","stopwords":["and"]}),
    );
    clone.register(Component::CharFilter, "mapping", mapping_filter(&[("x", "z")]));
    let second = clone.index_body(&Properties::default(), 1, 0);
    let first = &first["settings"]["analysis"];
    let second = &second["settings"]["analysis"];
    assert_eq!(first["analyzer"]["default"]["tokenizer"], "whole");
    assert_eq!(first["analyzer"]["default"]["filter"], json!(["case", "omit", "case"]));
    assert_eq!(first["analyzer"]["second"]["filter"], json!(["case"]));
    assert_eq!(first["analyzer"]["default"]["char_filter"], json!(["mapping"]));
    assert_eq!(first["tokenizer"]["whole"]["type"], "keyword");
    assert_eq!(first["tokenizer"]["path_tokenizer"]["delimiter"], ".");
    assert_eq!(first["tokenizer"]["exact"]["type"], "keyword");
    assert_eq!(first["tokenizer"]["words"]["type"], "whitespace");
    assert!(first["tokenizer"].get("0").is_none());
    assert_eq!(first["filter"]["omit"]["stopwords"], json!(["the"]));
    assert_eq!(second["filter"]["omit"]["stopwords"], json!(["and"]));
    assert_eq!(second["tokenizer"]["whole"]["type"], "whitespace");
    assert_eq!(first["normalizer"]["fold"]["filter"], json!(["case"]));
    assert_eq!(second["normalizer"]["fold"]["filter"], json!(["case", "uppercase"]));
    assert_eq!(first["filter"]["case"]["type"], "lowercase");
    assert_eq!(second["filter"]["case"]["type"], "uppercase");
    assert_eq!(first["char_filter"]["mapping"]["mappings"], json!(["x => y"]));
    assert_eq!(second["char_filter"]["mapping"]["mappings"], json!(["x => z"]));
}

#[test]
// PHP AnalysisAddressedTest::test_made_index_exposes_the_effective_analysis_settings
// PHP AnalysisAddressedTest::test_flat_analysis_list_replaces_the_entire_nested_setting
// PHP AnalysisAddressedTest::test_analyzer_assertions_read_scalar_component_lists
// PHP AnalysisAddressedTest::test_stopword_assertions_read_scalar_settings
// PHP AnalysisAddressedTest::test_standalone_normalizer_preserves_character_filter_references
// PHP AnalysisAddressedTest::test_normalizer_accepts_implicit_custom_type
// PHP AnalysisAddressedTest::normalizer_from_raw_accepts_the_custom_body
// PHP AnalysisAddressedTest::test_loaded_keyword_exposes_the_configured_normalizer
// PHP AnalysisAddressedTest::test_restored_text_keeps_an_explicit_search_analyzer_equal_to_default
fn settings_analysis_restoration() {
    let properties = Properties::from_raw(&json!({
        "title":{"type":"text","search_analyzer":"default"},
        "code":{"type":"keyword","normalizer":"code_field_normalizer"}
    }));
    let mut builder = Analysis::default();
    builder
        .configure(&json!({
            "analysis":{"analyzer":{"configured":{"type":"english"}}},
            "index.analysis.analyzer.configured.type":"german"
        }))
        .unwrap();
    let made = builder.index_body(&properties, 1, 0);
    assert_eq!(
        made["settings"]["analysis"]["analyzer"]["configured"],
        json!({"type":"german"})
    );

    let loaded = Analysis::from_settings(&json!({"settings":{
        "index":{"analysis":{
            "analyzer":{
                "words":{"tokenizer":"standard","filter":["lowercase","uppercase"]},
                "custom":{"filter":"lowercase, trim","char_filter":"html_strip, mapping"},
                "default_search":{"type":"whitespace"}
            },
            "normalizer":{"code_field_normalizer":{"char_filter":"symbols","filter":"uppercase"}},
            "filter":{"omit":{"type":"stop","stopwords":"a, the"}}
        }},
        "index.analysis.analyzer.words.filter":["lowercase"]
    }}))
    .unwrap();
    assert_eq!(
        loaded.component(Component::Analyzer, "words").unwrap()["filter"],
        json!(["lowercase"])
    );
    let custom = loaded.component(Component::Analyzer, "custom").unwrap();
    assert_eq!(custom["filter"], json!(["lowercase", "trim"]));
    assert_eq!(custom["char_filter"], json!(["html_strip", "mapping"]));
    assert_eq!(
        loaded.component(Component::TokenFilter, "omit").unwrap()["stopwords"],
        json!(["a", "the"])
    );
    let mapped = properties.to_raw();
    assert_eq!(mapped["title"]["search_analyzer"], "default");
    let normalizer = mapped["code"]["normalizer"].as_str().unwrap();
    assert_eq!(
        loaded.component(Component::Normalizer, normalizer).unwrap(),
        &json!({"type":"custom","char_filter":["symbols"],"filter":["uppercase"]})
    );
}

#[test]
// PHP AnalysisAddressedTest::test_field_analysis_cannot_replace_an_existing_tokenizer_with_different_settings
// PHP AnalysisAddressedTest::test_two_field_analyzers_cannot_share_a_tokenizer_name_with_different_settings
fn field_component_name_conflicts_are_atomic() {
    let mut index = Analysis::from_raw(json!({
        "tokenizer":{"words":{"type":"standard","max_token_length":20}},
        "analyzer":{"titles":{"tokenizer":"words"}}
    }))
    .unwrap();
    let field = Analysis::from_raw(json!({
        "tokenizer":{"words":{"type":"standard","max_token_length":50}},
        "analyzer":{"names":{"tokenizer":"words"}}
    }))
    .unwrap();
    assert_eq!(
        index.register_field_components(&field).unwrap_err(),
        "Tokenizer name `words` already exists."
    );
    assert_eq!(
        index.component(Component::Tokenizer, "words").unwrap()["max_token_length"],
        20
    );
    assert!(index.component(Component::Analyzer, "names").is_none());

    let field = |name: &str, pattern: &str| {
        let definitions = Analysis::from_raw(json!({
            "tokenizer":{"splitter":{"type":"pattern","pattern":pattern}},
            "analyzer":{(name):{"tokenizer":"splitter"}}
        }))
        .unwrap();
        Field::new(name, "text").with_analyzer(name, definitions)
    };
    let props = Properties::new([field("csv", ","), field("ssv", ",")]);
    let body = index.try_index_body(&props, 1, 0).unwrap();
    assert_eq!(body["settings"]["analysis"]["analyzer"]["ssv"]["tokenizer"], "splitter");
    assert_eq!(body["settings"]["analysis"]["tokenizer"]["splitter"]["pattern"], ",");
    let props = Properties::new([field("csv", ","), field("ssv", ";")]);
    assert_eq!(
        index.try_index_body(&props, 1, 0).unwrap_err(),
        "Tokenizer name `splitter` already exists."
    );
}

#[test]
// PHP AnalysisAddressedTest::test_synonyms_use_a_default_pipeline_defined_in_raw_settings
// PHP AnalysisAddressedTest::test_index_search_synonyms_serialize_grouped_and_directional_rules
// PHP AnalysisAddressedTest::test_hash_prefixed_synonyms_are_literal_terms
// PHP AnalysisAddressedTest::test_synonym_groups_expand_by_default
fn synonym_pipeline_settings_and_rules() {
    let mut analysis = Analysis::default();
    analysis
        .configure(&json!({
            "index.analysis.analyzer.default.tokenizer":"keyword",
            "analysis":{"filter":{"search_synonyms":{"type":"stop","stopwords":["the"]}}}
        }))
        .unwrap();
    analysis.search_synonyms(&[
        Synonym::Equivalent(&["bike", "bicycle"]),
        Synonym::To {
            from: &["coach", "shuttle"],
            to: "bus",
        },
        Synonym::Rule("van, minivan"),
        Synonym::Equivalent(&["#hashtag", "hash,tag"]),
    ]);
    let body = analysis.index_body(&Properties::default(), 1, 0);
    let definitions = &body["settings"]["analysis"];
    assert_eq!(definitions["analyzer"]["default_with_synonyms"]["tokenizer"], "keyword");
    assert_eq!(definitions["filter"]["search_synonyms"]["type"], "stop");
    assert_eq!(
        definitions["filter"]["search_synonyms_2"],
        json!({
            "type":"synonym_graph","expand":true,
            "synonyms":["bike, bicycle","coach, shuttle => bus","van, minivan",r"\#hashtag, hash\,tag"]
        })
    );
}

struct AnalysisIndex {
    client: reqwest::Client,
    url: String,
}

impl AnalysisIndex {
    async fn create(body: Value) -> Self {
        let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH")
            .or_else(|_| std::env::var("SIGMIE_TEST_OPENSEARCH"))
            .expect("Set one disposable engine endpoint");
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let url = format!(
            "{}/sigmie-analysis-{}-{timestamp}",
            endpoint.trim_end_matches('/'),
            std::process::id()
        );
        let client = reqwest::Client::new();
        let reply: Value = client.put(&url).json(&body).send().await.unwrap().json().await.unwrap();
        assert_eq!(reply["acknowledged"], true, "{reply}");
        Self { client, url }
    }

    async fn request(&self, method: reqwest::Method, suffix: &str, body: Option<Value>) -> Value {
        let mut request = self.client.request(method, format!("{}{suffix}", self.url));
        if let Some(body) = body {
            request = request.json(&body);
        }
        request.send().await.unwrap().json().await.unwrap()
    }

    async fn tokens(&self, text: &str, analyzer: Option<&str>, field: Option<&str>) -> Vec<String> {
        let mut body = json!({"text":text});
        if let Some(analyzer) = analyzer {
            body["analyzer"] = json!(analyzer);
        }
        if let Some(field) = field {
            body["field"] = json!(field);
        }
        let result = self.request(reqwest::Method::POST, "/_analyze", Some(body)).await;
        result["tokens"]
            .as_array()
            .unwrap_or_else(|| panic!("{result}"))
            .iter()
            .map(|token| token["token"].as_str().unwrap().to_owned())
            .collect()
    }

    async fn delete(self) {
        let result = self.request(reqwest::Method::DELETE, "", None).await;
        assert_eq!(result["acknowledged"], true, "{result}");
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP AnalysisAddressedTest::test_search_synonyms_skip_ngram_index_filters
// PHP AnalysisAddressedTest::test_search_synonyms_skip_incompatible_index_filters
// PHP AnalysisAddressedTest::test_search_synonyms_can_expand_a_removed_stopword
// PHP AnalysisAddressedTest::test_search_synonyms_parse_rules_before_filters_drop_terms
// PHP AnalysisAddressedTest::test_search_synonyms_expand_before_filtering_to_kept_words
// PHP AnalysisAddressedTest::test_synonym_analyzer_uses_the_effective_default_pipeline
// PHP AnalysisAddressedTest::test_index_filter_named_search_synonyms_keeps_its_definition
// PHP AnalysisAddressedTest::test_index_token_limit_does_not_shorten_search_synonym_rules
// PHP AnalysisAddressedTest::test_default_pipeline_preserves_interleaved_filter_order
async fn synonym_pipeline_engine_behavior() {
    let scenarios = [
        (
            vec![
                ("search_synonyms", json!({"type":"lowercase"})),
                ("grams", json!({"type":"ngram","min_gram":2,"max_gram":2})),
            ],
            "car, auto",
            "CAR",
            vec!["ca", "ar"],
            vec!["auto", "car"],
        ),
        (
            vec![
                ("case", json!({"type":"lowercase"})),
                ("delimit", json!({"type":"word_delimiter_graph"})),
                ("fingerprints", json!({"type":"fingerprint"})),
            ],
            "car, auto",
            "RED CAR",
            vec!["car red"],
            vec!["auto", "car", "red"],
        ),
        (
            vec![
                ("case", json!({"type":"lowercase"})),
                ("omit", json!({"type":"stop","stopwords":["the"]})),
            ],
            "the car => auto",
            "THE CAR",
            vec!["car"],
            vec!["auto"],
        ),
        (
            vec![("limit", json!({"type":"limit","max_token_count":1}))],
            "new york => nyc",
            "new york",
            vec!["new"],
            vec!["nyc"],
        ),
        (
            vec![
                ("uniq", json!({"type":"unique"})),
                ("long_words", json!({"type":"length","min":2})),
                (
                    "words_only",
                    json!({"type":"keep_types","types":["<ALPHANUM>","SYNONYM"]}),
                ),
            ],
            "a very very good 123 => excellent",
            "a very very good 123",
            vec!["very", "good"],
            vec!["excellent"],
        ),
        (
            vec![("allowed", json!({"type":"keep","keep_words":["nyc"]}))],
            "new york => nyc",
            "new york",
            vec![],
            vec!["nyc"],
        ),
    ];
    for (filters, rule, input, default_tokens, search_tokens) in scenarios {
        let mut analysis = Analysis::default();
        analysis.search_synonyms(&[Synonym::Rule(rule)]);
        for (name, settings) in filters {
            analysis.pipeline("default").token_filter(name, settings).unwrap();
        }
        let index = AnalysisIndex::create(analysis.index_body(&Properties::default(), 1, 0)).await;
        let normal = index.tokens(input, None, None).await;
        let mut search = index.tokens(input, Some("default_with_synonyms"), None).await;
        let dropped = if rule == "new york => nyc" && default_tokens.is_empty() {
            Some(index.tokens("new", Some("default_with_synonyms"), None).await)
        } else {
            None
        };
        index.delete().await;
        search.sort();
        assert_eq!(normal, default_tokens);
        assert_eq!(search, search_tokens);
        if let Some(dropped) = dropped {
            assert!(dropped.is_empty());
        }
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP AnalysisAddressedTest::test_field_search_synonyms_reach_the_mapping_and_query
// PHP AnalysisAddressedTest::test_field_search_synonyms_without_an_index_list_define_the_analyzer
// PHP AnalysisAddressedTest::test_direct_analyzer_on_a_text_subfield_is_registered
// PHP AnalysisTest::test_analyzer_on_an_object_field_runs_in_elasticsearch
async fn field_analyzers_reach_index_and_query() {
    let plain = Field::new("plain", "text").search_synonyms(true);
    let title = Field::new("title", "title").search_synonyms(true);
    let mut lower = Analysis::from_raw(json!({})).unwrap();
    lower.analyzer("lower", "standard", &[], &["lowercase"]);
    let mut exact = Analysis::from_raw(json!({})).unwrap();
    exact.analyzer("exact_terms", "keyword", &[], &[]);
    let body = Field::new("body", "text")
        .with_analyzer("lower", lower)
        .with_subfield(Field::new("exact", "text").with_analyzer("exact_terms", exact));
    let obj = Field::container("detail", "object", Properties::new([body]));
    let props = Properties::new([plain, title, obj]);
    for configured in [false, true] {
        let mut analysis = Analysis::default();
        if configured {
            analysis.search_synonyms(&[Synonym::Rule("car, auto")]);
        }
        let index = AnalysisIndex::create(analysis.index_body(&props, 1, 0)).await;
        let exact = index.tokens("one two", None, Some("detail.body.exact")).await;
        let body = index.tokens("One Two", None, Some("detail.body")).await;
        let missing = index.tokens("car", Some("default_with_synonyms"), None).await;
        let stored = index
            .request(
                reqwest::Method::PUT,
                "/_doc/1?refresh=true",
                Some(json!({
                    "plain":"auto", "title":"auto", "detail":{"body":"One Two"}
                })),
            )
            .await;
        let mut totals = vec![];
        for field in ["plain", "title", "detail.body.exact"] {
            let input = if field == "detail.body.exact" { "One Two" } else { "car" };
            let result = index
                .request(
                    reqwest::Method::POST,
                    "/_search",
                    Some(json!({
                        "query":{"match":{(field):input}}
                    })),
                )
                .await;
            totals.push(result["hits"]["total"]["value"].clone());
        }
        index.delete().await;
        assert_eq!(stored["result"], "created");
        assert_eq!(exact, ["one two"]);
        assert_eq!(body, ["one", "two"]);
        let hit = u8::from(configured);
        assert_eq!(totals, [json!(hit), json!(hit), json!(1)]);
        if !configured {
            assert_eq!(missing, ["car"]);
        } else {
            assert_eq!(missing.len(), 2);
            assert!(missing.contains(&"auto".to_owned()));
        }
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP AnalysisTest::analysis_has_char_filter_method
// PHP AnalysisTest::analysis_has_filter_method
// PHP AnalysisTest::analysis_tokenizer_method
// PHP AnalysisAddressedTest::test_dotted_analysis_setting_overrides_the_builder_tokenizer
// PHP AnalysisAddressedTest::test_replacing_a_registered_tokenizer_keeps_its_new_definition
// PHP AnalysisAddressedTest::test_literal_commas_in_synonym_terms_do_not_split_rules
// PHP AnalysisAddressedTest::test_space_mapping_matches_and_replaces_literal_whitespace
// PHP AnalysisAddressedTest::test_reading_a_restored_implicit_default_preserves_standard_analysis
// PHP AnalysisAddressedTest::test_restored_unconfigured_default_analyzer_lowercases_terms
async fn configured_and_restored_analyzers_reach_engine() {
    let mut analysis = Analysis::default();
    analysis
        .pipeline("default")
        .token_filter("case", json!({"type":"lowercase"}))
        .unwrap();
    analysis
        .configure(&json!({"index.analysis.analyzer.default.tokenizer":"keyword"}))
        .unwrap();
    analysis
        .pipeline("default")
        .token_filter("foo_stopwords", json!({"type":"stop","stopwords":["foo","bar"]}))
        .unwrap();
    analysis
        .pipeline("default")
        .char_filter("html_strip", json!({"type":"html_strip"}))
        .unwrap();
    analysis
        .pipeline("whole")
        .tokenizer("words", json!({"type":"whitespace"}));
    analysis.pipeline("whole").tokenizer("words", json!({"type":"keyword"}));
    analysis
        .pipeline("literal")
        .tokenizer("words", json!({"type":"keyword"}))
        .token_filter(
            "alias",
            synonyms(
                &[Synonym::To {
                    from: &["ACME, Inc."],
                    to: "publisher",
                }],
                false,
                true,
            ),
        )
        .unwrap();
    analysis
        .pipeline("spaces")
        .tokenizer("words", json!({"type":"keyword"}))
        .char_filter("spacer", mapping_filter(&[(" ", "_"), ("+", " ")]))
        .unwrap();

    let index = AnalysisIndex::create(analysis.index_body(&Properties::default(), 1, 0)).await;
    let default = index.tokens("Two Words", None, None).await;
    let whole = index.tokens("two words", Some("whole"), None).await;
    let publisher = index.tokens("ACME, Inc.", Some("literal"), None).await;
    let acme = index.tokens("ACME", Some("literal"), None).await;
    let spaces = index.tokens("a b+c", Some("spaces"), None).await;
    let stored = index.request(reqwest::Method::GET, "", None).await;
    let restored = Analysis::from_settings(stored.as_object().unwrap().values().next().unwrap()).unwrap();
    index.delete().await;
    assert_eq!(default, ["two words"]);
    assert_eq!(whole, ["two words"]);
    assert_eq!(publisher, ["publisher"]);
    assert_eq!(acme, ["ACME"]);
    assert_eq!(spaces, ["a_b c"]);
    let default_pipeline = restored.component(Component::Analyzer, "default").unwrap();
    assert_eq!(default_pipeline["tokenizer"], "keyword");
    assert_eq!(default_pipeline["filter"], json!(["case", "foo_stopwords"]));
    assert_eq!(default_pipeline["char_filter"], json!(["html_strip"]));
    assert!(restored.component(Component::Tokenizer, "keyword").is_some());
    assert!(restored.component(Component::TokenFilter, "foo_stopwords").is_some());
    assert!(restored.component(Component::CharFilter, "html_strip").is_some());

    let source = AnalysisIndex::create(json!({})).await;
    let stored = source.request(reqwest::Method::GET, "", None).await;
    let analysis = Analysis::from_settings(stored.as_object().unwrap().values().next().unwrap()).unwrap();
    let replayed = AnalysisIndex::create(analysis.index_body(&Properties::default(), 1, 0)).await;
    let lowercased = replayed.tokens("HELLO", None, None).await;
    replayed.delete().await;
    source.delete().await;
    assert_eq!(lowercased, ["hello"]);
}

#[test]
// PHP AnalysisAddressedTest::a_builtin_keyword_or_letter_tokenizer_is_created
// PHP AnalysisAddressedTest::autocomplete_german_normalization_loads_as_a_token_filter
// PHP AnalysisAddressedTest::test_contract_analyzer_can_use_an_implicit_tokenizer
// PHP AnalysisAddressedTest::test_registering_analyzer_with_builtin_tokenizer_reference
// PHP AnalysisAddressedTest::test_language_stopwords_restore_case_and_trailing_options
fn builtin_and_native_components_restore() {
    let analysis = Analysis::from_raw(json!({
        "analyzer":{
            "whole":{"tokenizer":"keyword"},
            "titles":{"tokenizer":"letter"},
            "plugin":{"type":"plugin_analyzer"},
            "autocomplete":{"tokenizer":"standard","filter":["autocomplete_german_normalization"]}
        },
        "filter":{
            "english":{"type":"stop","stopwords":"_english_","ignore_case":true,"remove_trailing":false},
            "german":{"type":"stop","stopwords":"_german_","ignore_case":true,"remove_trailing":false},
            "greek":{"type":"stop","stopwords":"_greek_","ignore_case":true,"remove_trailing":false}
        }
    }))
    .unwrap();
    let raw = analysis.to_raw();
    assert_eq!(raw["tokenizer"]["keyword"], json!({"type":"keyword"}));
    assert_eq!(raw["tokenizer"]["letter"], json!({"type":"letter"}));
    assert_eq!(raw["analyzer"]["autocomplete"]["tokenizer"], "standard");
    assert_eq!(raw["analyzer"]["plugin"], json!({"type":"plugin_analyzer"}));
    assert_eq!(
        raw["filter"]["autocomplete_german_normalization"],
        json!({"type":"german_normalization"})
    );
    for language in ["english", "german", "greek"] {
        assert_eq!(
            raw["filter"][language],
            json!({
                "type":"stop","stopwords":format!("_{language}_"),"ignore_case":true,"remove_trailing":false
            })
        );
    }
    let only_plugin = Analysis::from_raw(json!({"analyzer":{"plugin":{"type":"plugin_analyzer"}}})).unwrap();
    assert_eq!(only_plugin.to_raw()["tokenizer"], json!([]));
}

#[test]
fn analyzer_restoration_supplies_legacy_autocomplete_filters() {
    let analyzed = Analysis::from_raw(json!({
        "analyzer":{
            "english":{"tokenizer":"standard","filter":[
                "autocomplete_english_lowercase","autocomplete_english_stopwords","autocomplete_english_stemmer"
            ]},
            "german":{"tokenizer":"standard","filter":[
                "autocomplete_german_lowercase","autocomplete_german_stopwords","autocomplete_german_light_stemmer"
            ]},
            "greek":{"tokenizer":"standard","filter":[
                "autocomplete_greek_lowercase","autocomplete_greek_stopwords","autocomplete_greek_stemmer"
            ]}
        },
        "filter":{"autocomplete_english_stopwords":{"type":"stop","stopwords":["example"]}}
    }))
    .unwrap();
    let raw = analyzed.to_raw();
    for language in ["english", "german", "greek"] {
        let lower = &raw["filter"][format!("autocomplete_{language}_lowercase")];
        let stop = &raw["filter"][format!("autocomplete_{language}_stopwords")];
        let stemmer = if language == "german" { "light_german" } else { language };
        let stemmer_name = if language == "german" { "german_light" } else { language };
        assert_eq!(
            raw["filter"][format!("autocomplete_{stemmer_name}_stemmer")],
            json!({"type":"stemmer","language":stemmer})
        );
        assert_eq!(lower["type"], "lowercase");
        if language != "english" {
            assert_eq!(stop["stopwords"], format!("_{language}_"));
        }
    }
    assert_eq!(raw["filter"]["autocomplete_greek_lowercase"]["language"], "greek");
    assert_eq!(
        raw["filter"]["autocomplete_english_stopwords"]["stopwords"],
        json!(["example"])
    );
}

#[test]
// PHP AnalysisAddressedTest::the_search_synonym_analyzer_keeps_normalization_and_leaves_shingles_on_the_default
fn synonym_pipeline_settings_keep_shingles_on_default() {
    let mut analysis = Analysis::default();
    let mut default = analysis.pipeline("default");
    default.token_filter("lower", json!({"type":"lowercase"})).unwrap();
    default.token_filter("pairs", json!({"type":"shingle"})).unwrap();
    analysis.search_synonyms(&[Synonym::Rule("ipod, player")]);
    let body = analysis.index_body(&Properties::default(), 1, 0);
    let settings = &body["settings"]["analysis"];
    assert_eq!(settings["analyzer"]["default"]["filter"], json!(["lower", "pairs"]));
    assert_eq!(
        settings["analyzer"]["default_with_synonyms"]["filter"],
        json!(["lower", "search_synonyms"])
    );
    assert_eq!(settings["filter"]["pairs"]["type"], "shingle");
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH or SIGMIE_TEST_OPENSEARCH"]
// PHP AnalysisAddressedTest::test_builtin_shingle_survives_replaying_a_saved_index
// PHP AnalysisAddressedTest::test_search_synonyms_keep_raw_configured_filter_names
async fn replay_builtin_filter_and_keep_configured_filter_name() {
    let mut analysis = Analysis::default();
    analysis
        .configure(&json!({"analysis":{
            "analyzer":{"phrases":{"tokenizer":"standard","filter":["shingle"]}},
            "filter":{"search_synonyms":{"type":"stop","stopwords":["the"]}}
        }}))
        .unwrap();
    analysis.search_synonyms(&[Synonym::Rule("car, auto")]);
    let mut body = analysis.index_body(&Properties::default(), 1, 0);
    body["settings"]["max_shingle_diff"] = json!(0);
    let source = AnalysisIndex::create(body).await;
    let stored = source.request(reqwest::Method::GET, "", None).await;
    let restored = Analysis::from_settings(stored.as_object().unwrap().values().next().unwrap()).unwrap();
    source.delete().await;

    let mut body = restored.index_body(&Properties::default(), 1, 0);
    body["settings"]["max_shingle_diff"] = json!(0);
    let replayed = AnalysisIndex::create(body).await;
    let shingles = replayed.tokens("first second", Some("phrases"), None).await;
    let mut search = replayed.tokens("car", Some("default_with_synonyms"), None).await;
    replayed.delete().await;
    search.sort();
    assert_eq!(shingles, ["first", "first second", "second"]);
    assert_eq!(search, ["auto", "car"]);
    assert_eq!(
        restored.component(Component::TokenFilter, "search_synonyms").unwrap()["type"],
        "stop"
    );
    assert!(restored.component(Component::TokenFilter, "shingle").is_none());
}

#[test]
// PHP AnalysisAddressedTest::a_blueprint_can_rebuild_the_same_named_analysis_components
// PHP AnalysisAddressedTest::test_replacing_properties_discards_previous_field_components
// PHP AnalysisAddressedTest::test_constructor_accepts_normalizer_contract_implementations
// PHP AnalysisAddressedTest::test_contract_normalizer_components_are_collected
fn property_analysis_is_scoped_to_each_index_body() {
    let index = Analysis::default();
    let mut definition = Analysis::from_raw(json!({})).unwrap();
    definition
        .pipeline("title_field_analyzer")
        .token_filter("title_lower", json!({"type":"lowercase"}))
        .unwrap()
        .char_filter("title_html", json!({"type":"html_strip"}))
        .unwrap();
    let title = Field::new("title", "text").with_analyzer("title_field_analyzer", definition);
    let mut normalizer = Analysis::from_raw(json!({})).unwrap();
    normalizer.register(Component::TokenFilter, "fold_case", json!({"type":"lowercase"}));
    normalizer.register(Component::CharFilter, "letters", mapping_filter(&[("a", "b")]));
    normalizer.normalizer("fold", &["letters"], &["fold_case"]);
    let code = Field::new("code", "keyword").with_normalizer("fold", normalizer);
    let mut props = Properties::new([title, code]);
    let first = index.try_index_body(&props, 1, 0).unwrap();
    assert_eq!(first, index.try_index_body(&props, 1, 0).unwrap());
    assert_eq!(
        first["settings"]["analysis"]["analyzer"]["title_field_analyzer"]["filter"],
        json!(["title_lower"])
    );
    assert_eq!(
        first["settings"]["analysis"]["analyzer"]["title_field_analyzer"]["char_filter"],
        json!(["title_html"])
    );
    assert_eq!(
        first["settings"]["analysis"]["filter"]["fold_case"]["type"],
        "lowercase"
    );
    assert_eq!(
        first["settings"]["analysis"]["char_filter"]["letters"]["mappings"],
        json!(["a => b"])
    );
    assert_eq!(first["mappings"]["properties"]["code"]["normalizer"], "fold");
    props.insert(Field::new("title", "text"));
    let fresh = index.try_index_body(&props, 1, 0).unwrap();
    assert!(fresh["settings"]["analysis"]["filter"].get("title_lower").is_none());
    assert!(
        fresh["settings"]["analysis"]["analyzer"]
            .get("title_field_analyzer")
            .is_none()
    );
    assert!(fresh["settings"]["analysis"]["char_filter"].get("title_html").is_none());
}

#[test]
// PHP AnalysisAddressedTest::test_filtered_custom_stopwords_encode_as_a_list
// PHP AnalysisAddressedTest::test_filtered_escaped_html_tags_encode_as_a_list
// PHP AnalysisAddressedTest::test_filtered_marked_keywords_encode_as_a_list
// PHP AnalysisAddressedTest::test_filtered_token_character_classes_encode_as_a_list
// PHP AnalysisAddressedTest::test_word_lists_accept_a_term_under_the_type_key
fn ordered_engine_lists_discard_source_keys() {
    for (ty, key, value, position) in [
        ("stop", "stopwords", "and", 3),
        ("keyword_marker", "keywords", "City", 1),
        ("html_strip", "escaped_tags", "b", 2),
        ("ngram", "token_chars", "digit", 3),
    ] {
        let mut sparse = vec![None; position + 1];
        sparse[position] = Some(value);
        let definition = list_component(ty, key, sparse.into_iter().flatten());
        assert_eq!(definition[key], json!([value]));
    }
    assert_eq!(
        list_component(
            "stop",
            "stopwords",
            [("type", "often")].into_iter().map(|(_, term)| term)
        ),
        json!({"type":"stop","stopwords":["often"]})
    );
    assert_eq!(
        list_component(
            "keyword_marker",
            "keywords",
            [("type", "city")].into_iter().map(|(_, term)| term)
        ),
        json!({"type":"keyword_marker","keywords":["city"]})
    );
}

#[test]
// PHP AnalysisAddressedTest::test_filtered_stemming_pairs_keep_their_term_order
// PHP AnalysisAddressedTest::test_filtered_synonym_graph_rules_encode_as_a_list
// PHP AnalysisAddressedTest::test_filtered_synonym_terms_serialize_in_iteration_order
// PHP AnalysisAddressedTest::test_named_rule_groups_accept_type_as_a_key
fn ordered_rule_groups_discard_source_keys() {
    let rules = [
        Some(("type", ("run", ["running"].as_slice()))),
        None,
        Some(("fly", ("fly", ["flying", "flies"].as_slice()))),
    ];
    let rules = rules.into_iter().flatten().map(|(_, rule)| rule);
    assert_eq!(
        stemmer_overrides(rules)["rules"],
        json!(["running => run", "flying, flies => fly"])
    );
    let graph = [None, Some(Synonym::Rule("a, b"))];
    assert_eq!(
        synonyms(graph.iter().flatten(), true, true)["synonyms"],
        json!(["a, b"])
    );
    let terms = [None, Some("joy"), None, Some("fun")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    let groups = [
        ("group", Synonym::Equivalent(&terms)),
        (
            "type",
            Synonym::To {
                from: &["running"],
                to: "run",
            },
        ),
        ("solo", Synonym::Equivalent(&["solo"])),
    ];
    assert_eq!(
        synonyms(groups.iter().map(|(_, rule)| rule), false, true)["synonyms"],
        json!(["joy, fun", "running => run", "solo"])
    );
}

#[test]
// PHP AnalysisAddressedTest::zero_shard_count_and_pipeline_name_are_sent
fn explicit_zero_counts_and_pipeline_name_survive() {
    let mut analysis = Analysis::default();
    analysis.configure(&json!({"index.default_pipeline":"0"})).unwrap();
    let body = analysis.index_body(&Properties::default(), 0, 0);
    assert_eq!(body["settings"]["number_of_shards"], 0);
    assert_eq!(body["settings"]["number_of_replicas"], 0);
    assert_eq!(body["settings"]["default_pipeline"], "0");
}

#[tokio::test]
#[ignore = "requires Elasticsearch with first_line_with_letters"]
// PHP AnalysisAddressedTest::test_stored_native_character_filter_survives_index_lookup
async fn stored_native_character_filter_survives_index_lookup() {
    let mut analysis = Analysis::default();
    analysis
        .pipeline("header_text")
        .tokenizer("whole", json!({"type":"keyword"}))
        .char_filter("header", json!({"type":"first_line_with_letters"}))
        .unwrap();
    let index = AnalysisIndex::create(analysis.index_body(&Properties::default(), 1, 0)).await;
    let stored = index.request(reqwest::Method::GET, "", None).await;
    let restored = Analysis::from_settings(stored.as_object().unwrap().values().next().unwrap()).unwrap();
    let tokens = index.tokens("9\nABC", Some("header_text"), None).await;
    index.delete().await;
    assert_eq!(tokens, ["ABC"]);
    assert_eq!(
        restored.component(Component::CharFilter, "header"),
        Some(&json!({"type":"first_line_with_letters"}))
    );
}

#[test]
fn utility_analysis_registry_retains_native_filters_and_tokenizer_options() {
    let filters = json!({
        "greek_stopwords":{"type":"stop","stopwords":"_greek_"},
        "german_stopwords":{"type":"stop","stopwords":"_german_"},
        "english_stopwords":{"type":"stop","stopwords":"_english_"},
        "shorten":{"type":"truncate","length":7},
        "unique_terms":{"type":"unique","only_on_same_position":true},
        "ascii":{"type":"asciifolding"},
        "keywords":{"type":"keyword_marker","keywords":["sigmie"]},
        "limited":{"type":"limit","max_token_count":3},
        "english_light":{"type":"stemmer","language":"light_english"},
        "german_normalize":{"type":"german_normalization"},
        "greek_lowercase":{"type":"lowercase","language":"greek"}
    });
    let mut analysis = Analysis::from_raw(json!({"filter":filters})).unwrap();
    analysis
        .pipeline("non_letters_analyzer")
        .tokenizer("non_letters", json!({"type":"letter"}));
    analysis
        .pipeline("paths_analyzer")
        .tokenizer("paths", json!({"type":"path_hierarchy","delimiter":"."}));
    analysis.register(Component::TokenFilter, "lowercase_filter", json!({"type":"lowercase"}));
    let dash = json!({"type":"pattern_replace","pattern":"_","replacement":" "});
    analysis.register(Component::CharFilter, "dash_filter", dash.clone());
    assert_eq!(analysis.component(Component::CharFilter, "dash_filter"), Some(&dash));
    assert_eq!(analysis.component(Component::Analyzer, "missing"), None);
    let native = analysis.to_raw();
    for (name, value) in filters.as_object().unwrap() {
        assert_eq!(&native["filter"][name], value, "{name}");
    }
    assert_eq!(native["filter"]["lowercase_filter"], json!({"type":"lowercase"}));
    assert_eq!(native["tokenizer"]["non_letters"], json!({"type":"letter"}));
    assert_eq!(
        native["tokenizer"]["paths"],
        json!({"type":"path_hierarchy","delimiter":"."})
    );
    assert_eq!(native["analyzer"]["paths_analyzer"]["tokenizer"], "paths");
    let restored = Analysis::from_raw(native.clone()).unwrap();
    assert_eq!(restored.to_raw(), native);
}

#[test]
fn language_presets_match_php_filters_and_preserve_the_pipeline() {
    use sigmie::search::analysis::{Language, LanguageFilter::*};
    let mut analysis = Analysis::default();
    analysis.language = Some(Language::Greek);
    let mut pipeline = analysis.pipeline("default");
    for filter in [
        EnglishLightStemmer,
        EnglishLovinsStemmer,
        EnglishLowercase,
        EnglishMinimalStemmer,
        EnglishPorter2Stemmer,
        EnglishPossessiveStemmer,
        EnglishStemmer,
        EnglishStopwords,
        GermanLightStemmer,
        GermanLowercase,
        GermanMinimalStemmer,
        GermanNormalize,
        GermanStemmer,
        GermanStemmer2,
        GermanStopwords,
        GreekLowercase,
        GreekStemmer,
        GreekStopwords,
    ] {
        pipeline.language_filter(filter, None).unwrap();
    }
    pipeline.language_filter(GreekLowercase, Some("fold_greek")).unwrap();
    let body = analysis.index_body(&Properties::default(), 3, 1);
    let raw = &body["settings"]["analysis"];
    let mut fixture: Value = serde_json::from_str(include_str!("../../parity/search/requests.json")).unwrap();
    let expected = fixture["language_filters"].as_object_mut().unwrap();
    expected.insert("fold_greek".into(), expected["greek_lowercase"].clone());
    assert_eq!(raw["filter"].as_object().unwrap(), expected);
    let order: Vec<_> = expected.keys().collect();
    assert_eq!(raw["analyzer"]["default"]["filter"], json!(order));
    assert_eq!(body["mappings"]["_meta"]["language"], "greek");
    assert_eq!(Analysis::from_settings(&body).unwrap().language, Some(Language::Greek));
}

#[tokio::test]
#[ignore = "requires a disposable Elasticsearch or OpenSearch endpoint"]
async fn language_filters_analyze_text_on_the_engine() {
    use sigmie::search::analysis::LanguageFilter::*;
    let mut analysis = Analysis::default();
    for (name, filters) in [
        (
            "english_words",
            vec![EnglishLowercase, EnglishStopwords, EnglishStemmer],
        ),
        ("german_words", vec![GermanLowercase, GermanNormalize]),
        ("greek_words", vec![GreekLowercase]),
    ] {
        analysis.analyzer(name, "standard", &[], &[]);
        let mut pipeline = analysis.pipeline(name);
        for filter in filters {
            pipeline.language_filter(filter, None).unwrap();
        }
    }
    let index = AnalysisIndex::create(analysis.index_body(&Properties::default(), 1, 0)).await;
    let english = index.tokens("THE backpacks", Some("english_words"), None).await;
    let german = index.tokens("Tür", Some("german_words"), None).await;
    let greek = index.tokens("Κόσμος", Some("greek_words"), None).await;
    index.delete().await;
    assert_eq!(english, ["backpack"]);
    assert_eq!(german, ["tur"]);
    assert_eq!(greek, ["κοσμοσ"]);
}
