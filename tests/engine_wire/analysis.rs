use serde_json::{Value, json};
use sigmie::engine::{Client, Engine};

#[test]
fn configured_index_counts_survive_null_overrides_and_implicit_engine_defaults() {
    // IndexAddressedTest::test_null_shard_settings_keep_the_configured_counts
    // IndexAddressedTest::test_shard_count_rejects_fractional_values
    // IndexAddressedTest::test_audit_config_can_override_the_engine_default
    let mapping = json!({"properties":{
        "title":{"type":"search_as_you_type"}, "object":{"type":"object","properties":{}}
    }});
    let settings = json!({"number_of_shards":2,"number_of_replicas":1,"knn":true,"blocks.read":false});
    let definition = sigmie::engine::IndexDefinition::new(&settings, &mapping)
        .unwrap()
        .with_setting("index.number_of_shards", Value::Null)
        .unwrap()
        .with_setting("index.number_of_replicas", Value::Null)
        .unwrap()
        .with_setting("index.knn", json!(false))
        .unwrap();
    let raw = json!({
        "mappings":{"properties":{
            "title":{"type":"search_as_you_type","max_shingle_size":3,"doc_values":false},
            "object":{"type":"object"},
        }},
        "settings":{"index":{"number_of_shards":"2","number_of_replicas":"1","knn":"false"}}
    });
    assert!(definition.matches(&raw));
    let mut changed = raw.clone();
    changed["mappings"]["properties"]["title"]["max_shingle_size"] = json!(4);
    assert!(!definition.matches(&changed));
    assert!(definition.with_setting("index.number_of_shards", json!("2.5")).is_err());
}

#[test]
fn mixed_analysis_settings_deep_merge_and_serverless_matches_ignore_shard_counts() {
    let settings = json!({
        "number_of_shards": 1,
        "number_of_replicas": 2,
        "index.analysis.filter.stop_en": {"type": "stop", "stopwords": "_english_"},
        "analysis": {"analyzer": {"default": {"type": "standard"}}}
    });
    let mapping = json!({"properties": {"title": {"type": "text"}}});
    let definition = sigmie::engine::IndexDefinition::new(&settings, &mapping).unwrap();
    assert_eq!(
        definition.settings()["analysis"]["filter"]["stop_en"],
        json!({"type": "stop", "stopwords": "_english_"})
    );
    assert_eq!(
        definition.settings()["analysis"]["analyzer"]["default"],
        json!({"type": "standard"})
    );

    let serverless_raw = json!({
        "settings": {
            "index": {
                "analysis": {
                    "filter": {"stop_en": {"type": "stop", "stopwords": "_english_"}},
                    "analyzer": {"default": {"type": "standard"}}
                }
            }
        },
        "mappings": mapping
    });
    assert!(!definition.matches(&serverless_raw));
    assert!(definition.matches_for(&serverless_raw, true));
}

#[test]
fn analyzer_pipelines_reject_conflicting_named_filters() {
    // IndexBuilderTest::exception_on_char_filter_name_collision
    // IndexBuilderTest::exception_on_filter_name_collision
    // IndexAddressedTest::test_analysis_rejects_a_conflicting_char_filter_definition
    // IndexAddressedTest::test_analysis_rejects_a_conflicting_token_filter_definition
    use sigmie::search::analysis::{Analysis, mapping_filter};
    let mut analysis = Analysis::default();
    let mut pipeline = analysis.pipeline("default");
    pipeline.char_filter("bar", mapping_filter(&[("f", "b")])).unwrap();
    assert!(pipeline.char_filter("bar", mapping_filter(&[("a", "c")])).is_err());
    pipeline
        .token_filter("common_words", json!({"type":"stop","stopwords":["the"]}))
        .unwrap();
    assert!(
        pipeline
            .token_filter("common_words", json!({"type":"stop","stopwords":["a"]}))
            .is_err()
    );
    let raw = analysis.to_raw();
    assert_eq!(raw["char_filter"]["bar"]["mappings"], json!(["f => b"]));
    assert_eq!(raw["filter"]["common_words"]["stopwords"], json!(["the"]));
    for (stored, incoming) in [
        (
            json!({"filter":{"common_words":{"type":"stop","stopwords":["the"]}}}),
            json!({"filter":{"common_words":{"type":"stop","stopwords":["a"]}}}),
        ),
        (
            json!({"char_filter":{"symbols":{"type":"mapping","mappings":["& => and"]}}}),
            json!({"char_filter":{"symbols":{"type":"mapping","mappings":["& => plus"]}}}),
        ),
    ] {
        let stored = Analysis::from_raw(stored).unwrap();
        let mut incoming = Analysis::from_raw(incoming).unwrap();
        assert!(incoming.register_field_components(&stored).is_err());
    }
}

#[test]
fn application_index_definition_omits_shard_counts_only_on_serverless() {
    // IndexBuilderTest::index_serverless
    // IndexBuilderTest::serverless_connection_omits_index_shard_replica_settings
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let props = sigmie::search::Properties::default();
    let ordinary = sigmie::SigmieIndex::new(client.clone(), "logs", props.clone()).unwrap();
    let serverless = sigmie::SigmieIndex::new(client.with_serverless(), "logs", props).unwrap();
    let ordinary = ordinary.definition().unwrap();
    let serverless = serverless.definition().unwrap();
    assert_eq!(ordinary.settings()["number_of_shards"], 1);
    assert_eq!(ordinary.settings()["number_of_replicas"], 2);
    assert!(!serverless.settings().contains_key("number_of_shards"));
    assert!(!serverless.settings().contains_key("number_of_replicas"));
    assert_eq!(serverless.mappings(), ordinary.mappings());
}

#[test]
fn application_index_compiles_custom_defaults_and_numeric_named_analyzers() {
    // IndexAddressedTest::test_make_preserves_a_replacement_default_analyzer
    // IndexAddressedTest::test_analyzer_named_for_the_largest_integer_keeps_the_default
    // IndexAddressedTest::test_unprefixed_setting_overrides_the_engine_default
    // IndexBuilderTest::index_meta
    use sigmie::search::analysis::{Analysis, Component};
    use sigmie::search::{Field, Properties};

    let name = i64::MAX.to_string();
    let field_analysis = Analysis::from_raw(json!({"analyzer":{name.clone():{"tokenizer":"keyword"}}})).unwrap();
    let props = Properties::new([Field::new("title", "text").with_analyzer(&name, field_analysis)]);
    let client = Client::new("http://127.0.0.1:1", Engine::OpenSearch).unwrap();
    let mut index = sigmie::SigmieIndex::new(client, "books", props).unwrap();
    index.analysis.analyzer("default", "whole", &[], &[]);
    index
        .analysis
        .pipeline("default")
        .tokenizer("whole", json!({"type":"keyword"}))
        .token_filter("words", json!({"type":"lowercase"}))
        .unwrap();
    index.analysis.configure(&json!({"knn":false})).unwrap();
    let definition = index.definition().unwrap();
    let analyzers = &definition.settings()["analysis"]["analyzer"];
    assert_eq!(analyzers["default"]["tokenizer"], "whole");
    assert_eq!(analyzers["default"]["filter"], json!(["words"]));
    assert_eq!(analyzers[&name]["tokenizer"], "keyword");
    assert_eq!(definition.settings()["knn"], false);
    assert!(!definition.settings().contains_key("index.knn"));
    assert_eq!(definition.mappings()["_meta"]["created_by"], "sigmie");
    assert!(definition.mappings()["_meta"]["lib_version"].is_string());
    index
        .analysis
        .register(Component::Analyzer, "default", json!({"type":"english"}));
    assert_eq!(
        index.definition().unwrap().settings()["analysis"]["analyzer"]["default"],
        json!({"type":"english"})
    );
}

#[test]
fn restored_mapping_preserves_scalar_embeddings_and_drops_orphan_combos() {
    // IndexAddressedTest::test_scalar_embeddings_mapping_survives_a_round_trip
    // IndexAddressedTest::test_mapping_ignores_combo_metadata_for_a_missing_parent
    use sigmie::search::Mappings;
    let scalar = Mappings::from_raw(&json!({"properties":{"_embeddings":{"type":"keyword"}}})).unwrap();
    assert_eq!(
        scalar.to_raw(Engine::Elasticsearch)["properties"]["_embeddings"],
        json!({"type":"keyword"})
    );
    let orphan = Mappings::from_raw(&json!({
        "properties":{"title":{"type":"keyword"}},
        "_meta":{"user":"keep","_sigmie_fields":{"version":1,"fields":[
            {"path":"removed.label","combo":{"name":"label","sources":["title"]},"vectors":[]}
        ]}}
    }))
    .unwrap();
    assert_eq!(orphan.properties.field_names(false), ["title"]);
    assert_eq!(orphan.to_raw(Engine::Elasticsearch)["_meta"], json!({"user":"keep"}));
}

#[test]
fn application_index_snapshots_keep_analysis_mapping_and_synonym_stages() {
    // IndexAddressedTest::test_made_index_owns_its_mapping_properties
    // IndexAddressedTest::making_another_index_does_not_change_the_first_indexes_analysis
    // IndexAddressedTest::search_synonyms_follow_lowercase_and_folding
    // IndexAddressedTest::test_search_synonyms_reject_a_builtin_default_analyzer
    use sigmie::search::analysis::{Component, Synonym};
    use sigmie::search::{Field, Mappings, Properties};

    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let mut index =
        sigmie::SigmieIndex::new(client, "books", Properties::new([Field::new("isbn", "keyword")])).unwrap();
    index.analysis.analyzer("default", "standard", &[], &[]);
    index
        .analysis
        .pipeline("default")
        .token_filter("lower", json!({"type":"lowercase"}))
        .unwrap();
    let first = index.definition().unwrap();
    let mut view = Mappings::from_raw(first.mappings()).unwrap();
    view.properties.remove("isbn");
    assert!(view.properties.field_names(false).is_empty());
    index
        .analysis
        .pipeline("default")
        .token_filter("fold", json!({"type":"asciifolding"}))
        .unwrap();
    index
        .analysis
        .search_synonyms(&[Synonym::Equivalent(&["ipod", "i pod"])]);
    let second = index.definition().unwrap();
    let analyzers = &second.settings()["analysis"]["analyzer"];
    assert_eq!(analyzers["default"]["filter"], json!(["lower", "fold"]));
    assert_eq!(
        analyzers["default_with_synonyms"]["filter"],
        json!(["lower", "fold", "search_synonyms"])
    );
    assert_eq!(
        first.settings()["analysis"]["analyzer"]["default"]["filter"],
        json!(["lower"])
    );
    assert!(second.mappings()["properties"]["isbn"].is_object());

    index
        .analysis
        .register(Component::Analyzer, "default", json!({"type":"keyword"}));
    assert_eq!(
        index.definition().unwrap_err().to_string(),
        "Search synonyms require a custom default analyzer."
    );
}

#[test]
fn restored_mapping_fields_resolve_explicit_builtin_names_and_nested_analyzers() {
    // IndexAddressedTest::test_index_restore_resolves_an_explicit_analyzer_named_standard_or_simple
    // IndexAddressedTest::test_nested_field_analyzers_are_exposed_by_the_mapping
    use sigmie::search::Mappings;
    use sigmie::search::analysis::Component;
    let mapping = Mappings::from_raw(&json!({
        "settings":{"index":{"analysis":{"analyzer":{
            "standard":{"type":"keyword"},
            "simple":{"type":"whitespace"},
            "book_title":{"tokenizer":"standard","filter":["lowercase"]}
        }}}},
        "mappings":{"properties":{
            "exact":{"type":"text","analyzer":"standard"},
            "words":{"type":"text","analyzer":"simple"},
            "book":{"properties":{"title":{"type":"text","analyzer":"book_title"}}}
        }}
    }))
    .unwrap();
    for (field, name, key, value) in [
        ("exact", "standard", "type", "keyword"),
        ("words", "simple", "type", "whitespace"),
        ("book.title", "book_title", "tokenizer", "standard"),
    ] {
        let field = mapping.properties.resolve(field).unwrap().0;
        assert_eq!(field.to_raw()["analyzer"], name);
        assert_eq!(
            mapping.analysis.component(Component::Analyzer, name).unwrap()[key],
            value
        );
    }
}

#[test]
fn application_index_merges_each_mapping_metadata_update() {
    // IndexBuilderTest::custom_meta_multiple_calls
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let index = sigmie::SigmieIndex::new(client, "books", sigmie::search::Properties::default())
        .unwrap()
        .with_metadata(json!({"department":"engineering"}).as_object().unwrap().clone())
        .with_metadata(json!({"version":"2.0"}).as_object().unwrap().clone())
        .with_metadata(json!({"custom_field":"custom_value"}).as_object().unwrap().clone());
    let definition = index.definition().unwrap();
    let metadata = &definition.mappings()["_meta"];
    assert_eq!(metadata["department"], "engineering");
    assert_eq!(metadata["version"], "2.0");
    assert_eq!(metadata["custom_field"], "custom_value");
    assert_eq!(metadata["created_by"], "sigmie");
    assert!(metadata["lib_version"].is_string());
    assert!(metadata["language"].is_string());
}

#[test]
fn explicit_language_components_preserve_named_index_configuration() {
    // IndexAddressedTest::test_language_selection_preserves_the_index_definition
    // IndexAddressedTest::test_language_builder_accepts_an_alias_after_language_selection
    // IndexAddressedTest::test_language_selection_uses_its_configured_tokenizer
    // IndexAddressedTest::language_keeps_the_serverless_flag
    use sigmie::search::analysis::Synonym;
    use sigmie::search::{Field, Properties};

    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch)
        .unwrap()
        .with_serverless();
    let mut index = sigmie::SigmieIndex::new(client, "articles", Properties::new([Field::new("isbn", "keyword")]))
        .unwrap()
        .with_metadata(json!({"edition":2}).as_object().unwrap().clone());
    index.shards = 4;
    index.replicas = 3;
    index.analysis.analyzer("default", "standard", &[], &[]);
    index
        .analysis
        .pipeline("default")
        .token_filter("fold", json!({"type":"lowercase"}))
        .unwrap();
    index.analysis.configure(&json!({"refresh_interval":"30s"})).unwrap();
    index.analysis.search_synonyms(&[Synonym::Rule("book, volume")]);
    let first = index.definition().unwrap();
    index
        .analysis
        .pipeline("default")
        .tokenizer("whole_title", json!({"type":"keyword"}))
        .token_filter("english_stemmer", json!({"type":"stemmer","language":"english"}))
        .unwrap();
    let second = index.definition().unwrap();
    assert_eq!(index.name(), "articles");
    assert_eq!(index.properties().field_names(false), ["isbn"]);
    assert_eq!(first.mappings(), second.mappings());
    assert_eq!(second.mappings()["_meta"]["edition"], 2);
    assert_eq!(second.settings()["refresh_interval"], "30s");
    for definition in [&first, &second] {
        assert!(!definition.settings().contains_key("number_of_shards"));
        assert!(!definition.settings().contains_key("number_of_replicas"));
    }
    let raw = &second.settings()["analysis"];
    assert_eq!(raw["analyzer"]["default"]["tokenizer"], "whole_title");
    assert_eq!(raw["tokenizer"]["whole_title"], json!({"type":"keyword"}));
    assert_eq!(raw["analyzer"]["default"]["filter"], json!(["fold", "english_stemmer"]));
    assert!(raw["analyzer"]["default_with_synonyms"].is_object());
}

#[test]
fn application_index_rejects_a_pipeline_on_a_builtin_default_analyzer() {
    // IndexAddressedTest::test_configuring_a_builtin_default_analyzer_pipeline_fails
    use sigmie::search::{Properties, analysis::Component};
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let mut index = sigmie::SigmieIndex::new(client, "books", Properties::default()).unwrap();
    index
        .analysis
        .register(Component::Analyzer, "default", json!({"type":"standard"}));
    assert!(index.definition().is_ok());
    index
        .analysis
        .pipeline("default")
        .tokenizer("whole", json!({"type":"keyword"}));
    assert_eq!(
        index.definition().unwrap_err().to_string(),
        "The default analyzer must be custom to configure its pipeline."
    );
}

#[test]
fn compiled_field_analyzers_keep_their_own_stages_and_paths() {
    // IndexAddressedTest::a_field_analyzer_keeps_only_its_own_filters
    // IndexAddressedTest::a_dotted_field_path_keeps_its_own_analyzer
    // IndexAddressedTest::a_subfield_analyzer_keeps_its_parent_path
    use sigmie::search::analysis::Analysis;
    use sigmie::search::{Field, Properties, Search};

    fn custom(field: &str, name: &str, filter: &str, kind: &str) -> Field {
        let analysis = Analysis::from_raw(json!({
            "analyzer":{name:{"tokenizer":"standard","filter":[filter]}},
            "filter":{filter:{"type":kind}}
        }))
        .unwrap();
        Field::new(field, "text").with_analyzer(name, analysis)
    }
    let properties = Properties::new([
        Field::container(
            "author",
            "object",
            Properties::new([custom("bio", "author%2Ebio_field_analyzer", "bio_lower", "lowercase")]),
        ),
        custom("author_bio", "author_bio_field_analyzer", "bio_upper", "uppercase"),
        Field::new("title", "text").with_subfield(custom(
            "exact",
            "title%2Eexact_field_analyzer",
            "title_exact_lower",
            "lowercase",
        )),
        Field::new("headline", "text").with_subfield(custom(
            "exact",
            "headline%2Eexact_field_analyzer",
            "headline_exact_upper",
            "uppercase",
        )),
    ]);
    let mut analysis = Analysis::default();
    analysis.analyzer("default", "standard", &[], &["index_lower", "index_stop"]);
    let body = analysis.try_index_body(&properties, 1, 0).unwrap();
    let analyzers = &body["settings"]["analysis"]["analyzer"];
    assert_eq!(analyzers["default"]["filter"], json!(["index_lower", "index_stop"]));
    for (path, name, filter) in [
        ("author.bio", "author%2Ebio_field_analyzer", "bio_lower"),
        ("author_bio", "author_bio_field_analyzer", "bio_upper"),
        ("title.exact", "title%2Eexact_field_analyzer", "title_exact_lower"),
        (
            "headline.exact",
            "headline%2Eexact_field_analyzer",
            "headline_exact_upper",
        ),
    ] {
        let field = properties.resolve(path).unwrap().0;
        assert_eq!(field.to_raw()["analyzer"], name);
        assert_eq!(analyzers[name]["filter"], json!([filter]));
        let mut search = Search::new(&properties);
        let request = search
            .scoped_query("x", 1.0, Some(vec![path.into()]))
            .make_search()
            .unwrap()
            .to_string();
        assert!(request.contains(&format!("\"{path}\"")), "{request}");
        assert!(request.contains(&format!("\"{name}\"")), "{request}");
    }
}
