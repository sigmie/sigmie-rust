use serde_json::{Value, json};
use sigmie::{
    engine::Engine,
    search::{
        Field, Mappings, Properties, Search,
        analysis::{Analysis, Component},
        parse_sort,
    },
};

fn field_clauses(input: &Value) -> &[Value] {
    input["bool"]["should"][0]["function_score"]["query"]["bool"]["should"]
        .as_array()
        .unwrap()
}

#[test]
// PHP MappingsAddressedTest::a_case_sensitive_keyword_mapping_has_no_normalizer
// PHP MappingsAddressedTest::a_completion_mapping_has_no_analyzer
// PHP MappingsAddressedTest::category_mapping_includes_keyword_and_sortable
// PHP MappingsAddressedTest::test_builder_scaled_float_shortcut_forwards_the_factor
// PHP MappingsAddressedTest::price_type_is_scaled_float
// PHP MappingsAddressedTest::test_builder_mode_switch_drops_text_only_prefix_mapping
// PHP MappingsAddressedTest::test_builder_unsortable_mapping_types_have_no_sort_field
// PHP MappingsAddressedTest::test_builder_searchable_facet_has_a_terms_field
// PHP MappingsAddressedTest::test_builder_accepts_plain_text_as_a_custom_subfield
// PHP MappingsAddressedTest::test_builder_explicit_keyword_subfields_enable_filter_and_sort
// PHP MappingsAddressedTest::test_plain_text_has_no_sort_or_filter_subfield_name
// PHP MappingsAddressedTest::test_keyword_subfield_counts_as_a_text_field_child
// PHP MappingsAddressedTest::test_enabling_keyword_replaces_a_text_subfield_of_that_name
fn typed_mapping_builders_emit_their_native_options() {
    let category = Field::new("genre", "category");
    let category_raw = category.to_raw();
    assert_eq!(category.kind(), "category");
    assert_eq!(category_raw["fields"]["keyword"]["type"], "keyword");
    assert_eq!(category_raw["fields"]["sortable"]["type"], "keyword");
    assert_eq!(category.exact_name("genre").as_deref(), Some("genre.keyword"));
    assert_eq!(category.sort_name("genre").as_deref(), Some("genre.sortable"));

    let tag = Field::case_sensitive_keyword("tag");
    assert_eq!(tag.ty(), "keyword");
    assert!(tag.to_raw().get("normalizer").is_none());
    let mass = Field::new("mass", "price").with_scaling_factor(1000.);
    assert_eq!(mass.ty(), "scaled_float");
    assert_eq!(mass.mapping_options()["scaling_factor"].as_f64(), Some(1000.));

    let completion = Field::new("suggest", "name").with_completion();
    assert_eq!(completion.to_raw(), json!({"type":"completion"}));
    assert_eq!(completion.sort_name("suggest"), None);
    for kind in ["object", "nested", "dense_vector"] {
        assert_eq!(Field::new("unsortable", kind).sort_name("unsortable"), None);
    }

    let text = Field::text("body").with_subfield(Field::text("words"));
    assert_eq!(text.to_raw()["fields"]["words"]["type"], "text");
    assert_eq!(text.exact_name("body"), None);
    assert_eq!(text.sort_name("body"), None);
    let text = text
        .with_subfield(Field::new("keyword", "text"))
        .with_keyword()
        .with_subfield(Field::new("sortable", "keyword"));
    assert!(text.has_fields());
    assert_eq!(text.to_raw()["fields"]["keyword"]["type"], "keyword");
    assert_eq!(text.exact_name("body").as_deref(), Some("body.keyword"));
    assert_eq!(text.sort_name("body").as_deref(), Some("body.sortable"));
}

#[test]
// PHP MappingsAddressedTest::a_custom_analyzer_keeps_the_subfields
// PHP MappingsAddressedTest::a_keyword_subfield_named_zero_stays_in_the_mapping
// PHP MappingsAddressedTest::mapping_roundtrip_preserves_caller_subfields_and_keyword_selection
// PHP MappingsAddressedTest::test_adding_a_numeric_subfield_to_a_clone_keeps_existing_fields
// PHP MappingsAddressedTest::test_direct_text_restore_keeps_both_analyzers
// PHP MappingsAddressedTest::test_external_configured_keyword_remains_filterable_after_two_restores
// PHP MappingsAddressedTest::test_replacing_the_selected_keyword_updates_filterability
// PHP MappingsAddressedTest::test_restored_text_selects_a_keyword_subfield_regardless_of_mapping_order
// PHP MappingsAddressedTest::test_selecting_keyword_keeps_a_restored_exact_subfield
// PHP MappingsAddressedTest::test_restored_text_keeps_native_indexing_options
// PHP MappingsAddressedTest::test_partial_index_prefix_settings_survive_restoration
fn text_multifields_and_analyzers_survive_restoration() {
    let raw = json!({"body":{
        "type":"text","analyzer":"simple","search_analyzer":"standard","norms":false,
        "term_vector":"with_positions_offsets","index_options":"offsets","index_prefixes":{"max_chars":8},
        "meta":{"source":"external"},
        "fields":{"keyword":{"type":"text"},"exact":{"type":"keyword","ignore_above":64}}
    }});
    let once = Properties::from_raw(&raw);
    let again = Properties::from_raw(&once.to_raw());
    let text = again.resolve("body").unwrap().0;
    let mut expected = raw["body"].clone();
    expected["index_prefixes"]["min_chars"] = json!(2);
    assert_eq!(text.to_raw(), expected);
    assert_eq!(text.indexed_prefix_name("body").as_deref(), Some("body._index_prefix"));
    assert_eq!(text.exact_name("body").as_deref(), Some("body.exact"));
    assert_eq!(text.search_analyzer(&Analysis::default()), "standard");
    assert_eq!(text.clone().with_keyword().to_raw(), expected);
    let clone = text.clone().with_subfield(Field::new("0", "keyword"));
    assert!(text.to_raw()["fields"].get("0").is_none());
    assert_eq!(clone.to_raw()["fields"]["0"]["type"], "keyword");
    assert_eq!(clone.to_raw()["fields"]["exact"]["ignore_above"], 64);
    let replaced = text.clone().with_subfield(Field::new("exact", "text"));
    assert_eq!(replaced.exact_name("body"), None);
    let explicit = text.clone().with_analyzer(
        "custom",
        Analysis::from_raw(json!({
            "analyzer":{"custom":{"type":"english"}}
        }))
        .unwrap(),
    );
    assert_eq!(explicit.to_raw()["fields"], text.to_raw()["fields"]);

    let fresh = Field::new("body", "text").with_subfield(Field::new("exact", "keyword"));
    let present = Properties::new([
        fresh.clone(),
        Field::new("absent", "text"),
        Field::raw("empty", json!({"type":"text","fields":{}})),
    ]);
    for engine in [Engine::Elasticsearch, Engine::OpenSearch] {
        let exported = present.to_raw_for(engine);
        assert!(exported["absent"].get("fields").is_none());
        assert_eq!(exported["empty"]["fields"], json!({}));
        let restored = Properties::from_raw(&exported);
        assert_eq!(restored.to_raw_for(engine), exported);
        for mut body in [fresh.clone(), restored.resolve("body").unwrap().0.clone()] {
            assert!(
                body.set_mapping_option("fields", json!({"number":{"type":"long"}}))
                    .is_err()
            );
            assert!(body.to_raw()["fields"].get("exact").is_some());
            let failed = body.configure_subfields(|fields| {
                fields.remove("exact").unwrap();
                Err("Schema source unavailable".into())
            });
            assert_eq!(failed.unwrap_err(), "Schema source unavailable");
            assert_eq!(body.exact_name("body").as_deref(), Some("body.exact"));
            body.configure_subfields(|fields| {
                fields.remove("exact").unwrap();
                fields.insert(Field::new("number", "long"));
                Ok(())
            })
            .unwrap();
            let edited = Properties::new([body.clone()]);
            let exported = edited.to_raw_for(engine);
            assert_eq!(
                exported["body"]["fields"],
                json!({"number":{"type":"long","meta":{"type":"long"}}})
            );
            let round_trip = Properties::from_raw(&exported);
            for schema in [&edited, &round_trip] {
                assert!(schema.resolve("body.exact").is_none());
                assert_eq!(schema.resolve("body.number").unwrap().0.ty(), "long");
                assert_eq!(
                    sigmie::search::parse_filter_clause(schema, "body.number:7")
                        .and_then(sigmie::search::Parsed::strict),
                    Ok(json!({"term":{"body.number":{"value":"7","boost":1}}})),
                );
            }
            body.configure_subfields(|fields| {
                fields.remove("number").unwrap();
                Ok(())
            })
            .unwrap();
            assert!(!body.has_fields());
            assert_eq!(body.to_raw()["fields"], json!({}));
        }
    }
}

#[test]
// PHP MappingsAddressedTest::a_custom_field_option_named_two_stays
// PHP MappingsAddressedTest::a_field_meta_key_named_one_stays
// PHP MappingsAddressedTest::a_name_mapping_decoded_as_objects_is_restored
// PHP MappingsAddressedTest::a_name_mapping_keeps_its_subfields
// PHP MappingsAddressedTest::a_name_mapping_restores_name_queries
// PHP MappingsAddressedTest::mapping_roundtrip_preserves_an_ip_field_and_its_options
// PHP MappingsAddressedTest::mapping_roundtrip_preserves_custom_field_metadata
// PHP MappingsAddressedTest::mapping_roundtrip_preserves_specialized_text_classes"html"
// PHP MappingsAddressedTest::mapping_roundtrip_preserves_specialized_text_classes"long_text"
// PHP MappingsAddressedTest::mapping_roundtrip_preserves_specialized_text_classes"short_text"
// PHP MappingsAddressedTest::mapping_roundtrip_restores_the_named_boost_field
// PHP MappingsAddressedTest::test_external_text_keeps_user_metadata_named_type
// PHP MappingsAddressedTest::test_native_scalar_mapping_options_survive_restoration
// PHP MappingsAddressedTest::test_restoring_native_fields_preserves_their_metadata
// PHP MappingsAddressedTest::test_restoring_a_keyword_keeps_its_native_normalization_and_options
// PHP MappingsAddressedTest::test_restored_keyword_keeps_the_index_normalizer
// PHP MappingsAddressedTest::test_restored_keyword_keeps_the_stored_normalizer
// PHP MappingsAddressedTest::test_empty_keyword_subfields_serialize_as_an_object
// PHP MappingsAddressedTest::test_restored_containers_keep_their_indexing_options
// PHP MappingsAddressedTest::test_fractional_scaling_factor_survives_restoration
// PHP MappingsAddressedTest::test_restored_date_range_preserves_its_bound_format
// PHP MappingsAddressedTest::restored_category_keeps_its_class
// PHP MappingsAddressedTest::restored_text_keeps_keyword_and_sortable
// PHP MappingsTest::field_mapping_from_raw_double
fn native_mapping_options_round_trip() {
    let raw = json!({
        "address":{"type":"ip","index":false,"null_value":"192.0.2.1","meta":{"1":"origin"},"2":"custom"},
        "body":{"type":"text","meta":{"type":"description"}},
        "tag":{"type":"keyword","normalizer":"folding","ignore_above":128,"doc_values":false},
        "plain":{"type":"keyword","fields":[]},
        "sku":{"type":"keyword","ignore_above":80,"fields":{"0":{"type":"keyword"}}},
        "enabled":{"type":"boolean","null_value":true},
        "count":{"type":"integer","coerce":false,"store":true},
        "dense":{"type":"double","coerce":false},
        "period":{"type":"date_range","format":"dd/MM/uuuu"},
        "price":{"type":"scaled_float","scaling_factor":0.5},
        "room":{"type":"object","dynamic":"strict","properties":{"label":{"type":"keyword"}}},
        "items":{"type":"nested","enabled":false},
        "author":Field::new("author","name").to_raw(),
        "kind":Field::new("kind","category").to_raw(),
        "weight":Field::new("weight","boost").to_raw(),
        "html":Field::new("html","html").to_raw(),
        "long":Field::new("long","long_text").to_raw(),
        "short":Field::new("short","short_text").to_raw()
    });
    let props = Properties::from_raw(&raw);
    let mut expected = raw.clone();
    expected["plain"]["fields"] = json!({});
    assert_eq!(props.to_raw(), expected);
    for (name, kind) in [
        ("body", "text"),
        ("author", "name"),
        ("kind", "category"),
        ("weight", "boost"),
        ("html", "h_t_m_l"),
        ("long", "long_text"),
        ("short", "short_text"),
        ("dense", "double"),
    ] {
        assert_eq!(props.resolve(name).unwrap().0.kind(), kind);
    }
    let body = props
        .resolve("body")
        .unwrap()
        .0
        .clone()
        .with_metadata(json!({"unit":"box","0":"inventory"}).as_object().unwrap().clone());
    assert_eq!(
        body.to_raw()["meta"],
        json!({"type":"description","unit":"box","0":"inventory"})
    );
    let mut search = Search::new(&props);
    search.query("Alice");
    let clauses = search.make_search().unwrap();
    assert!(clauses.to_string().contains("author.author_text"));
}

#[test]
// PHP MappingsAddressedTest::a_field_path_named_eight_stays_on_fields_of_type
// PHP MappingsAddressedTest::an_added_container_keeps_its_descendant_path
// PHP MappingsAddressedTest::an_object_mapping_keeps_its_properties
// PHP MappingsAddressedTest::attaching_properties_to_another_container_keeps_the_first_paths
// PHP MappingsAddressedTest::created_nested_field_keeps_its_nested_path
// PHP MappingsAddressedTest::id_sortable_name_uses_the_field_path
// PHP MappingsAddressedTest::names_use_the_full_field_path
// PHP MappingsAddressedTest::nested_object_child_keeps_nested_path
// PHP MappingsAddressedTest::object_and_nested_numbers_sort_on_the_full_field_path
// PHP MappingsAddressedTest::parent_named_zero_stays_in_the_child_path
// PHP MappingsAddressedTest::test_builder_greater_than_in_field_names_preserves_nested_scope
// PHP MappingsAddressedTest::test_contract_adding_a_field_to_a_cloned_builder_keeps_the_original_schema
// PHP MappingsAddressedTest::test_contract_field_containers_accept_named_properties
// PHP MappingsAddressedTest::test_copy_preserves_deep_descendant_paths
// PHP MappingsAddressedTest::test_empty_containers_report_no_fields
// PHP MappingsAddressedTest::test_empty_nested_mapping_restores_a_nested_container
// PHP MappingsAddressedTest::test_field_inserted_under_nested_object_inherits_its_scope
// PHP MappingsAddressedTest::test_generic_field_name_uses_its_container_path
// PHP MappingsAddressedTest::test_legacy_field_path_selects_the_innermost_nested_scope
// PHP MappingsAddressedTest::test_literal_dotted_container_lookup
// PHP MappingsAddressedTest::test_moving_a_container_updates_child_field_paths
// PHP MappingsAddressedTest::test_named_properties_propagate_paths_to_all_descendants
// PHP MappingsAddressedTest::test_nested_path_uses_the_innermost_boundary
// PHP MappingsAddressedTest::test_properties_append_uses_the_field_name
// PHP MappingsAddressedTest::test_replacing_nested_object_properties_keeps_their_scope
// PHP MappingsTest::properties_field_no_found
fn relative_schema_nodes_get_paths_from_their_current_parent() {
    let children = Properties::new([
        Field::new("os.name", "keyword"),
        Field::new("priority", "integer"),
        Field::new("id", "id"),
    ]);
    let first = Field::container("host.info", "object", children.clone());
    let second = Field::container("x>y", "nested", children.clone());
    let mut props = Properties::new([first, second, Field::new("8", "keyword"), Field::new("a>b", "keyword")]);
    assert!(props.resolve("does.not.exist").is_none());
    assert_eq!(props.resolve("host.info.os.name").unwrap().0.name, "os.name");
    assert_eq!(props.resolve("x>y.os.name").unwrap().1, Some("x>y"));
    assert_eq!(props.resolve("a>b").unwrap().1, None);
    assert_eq!(children.resolve("os.name").unwrap().1, None);
    let (path, id) = props.fields().into_iter().find(|(path, _)| path == "x>y.id").unwrap();
    assert_eq!(id.sort_name(&path).as_deref(), Some("x>y.id.sortable"));
    assert_eq!(id.names(&path), ["x>y.id", "x>y.id.sortable"]);
    assert_eq!(
        props
            .fields_of_type("keyword")
            .iter()
            .map(|(path, _)| path.as_str())
            .collect::<Vec<_>>(),
        ["host.info.os.name", "x>y.os.name", "8", "a>b"]
    );
    let sort = parse_sort(&props, "host.info.priority:asc x>y.priority:desc");
    assert_eq!(sort.value[0]["host.info.priority"], "asc");
    assert_eq!(sort.value[1]["x>y.priority"]["nested"]["path"], "x>y");
    let child = Field::container("inside", "nested", Properties::new([Field::new("priority", "integer")]));
    let outer = Field::container(
        "0",
        "nested",
        Properties::new([Field::container("obj", "object", Properties::new([child]))]),
    );
    props.insert(outer.clone());
    assert_eq!(props.resolve("0.obj.inside.priority").unwrap().1, Some("0.obj.inside"));
    let mut clone = props.clone();
    clone.insert(Field::container("moved", "nested", outer.children.clone()));
    assert_eq!(
        clone.resolve("moved.obj.inside.priority").unwrap().1,
        Some("moved.obj.inside")
    );
    assert!(props.resolve("moved.obj.inside.priority").is_none());
    let replacement = Field::container("0", "nested", Properties::new([Field::new("new", "keyword")]));
    clone.insert(replacement);
    assert_eq!(clone.resolve("0.new").unwrap().1, Some("0"));
    assert!(clone.resolve("0.obj.inside.priority").is_none());
    let raw = Properties::from_raw(&json!({"empty":{"type":"nested","properties":{}}}));
    let empty = raw.resolve("empty").unwrap().0;
    assert_eq!(empty.ty(), "nested");
    assert!(!empty.has_fields());
    assert!(raw.fields().is_empty());
}

#[test]
// PHP MappingsAddressedTest::test_builder_dotted_name_uses_a_local_multifield_name
// PHP MappingsAddressedTest::test_builder_field_names_are_safe_as_analysis_setting_keys
// PHP MappingsAddressedTest::name_fields_keep_their_own_gram_ranges
// PHP MappingsAddressedTest::test_builder_preset_accepts_explicit_analyzer
// PHP MappingsAddressedTest::test_copy_targets_with_sparse_keys_encode_as_a_list
// PHP MappingsAddressedTest::test_generic_field_serializes_copy_target
fn field_helpers_keep_user_facing_names_and_engine_components_separate() {
    let props = Properties::new([
        Field::new("person.name", "name").with_name_grams(2, 3),
        Field::new("last", "name").with_name_grams(4, 6),
        Field::new("_title", "title").with_analyzer(
            "exact_title",
            Analysis::from_raw(json!({"analyzer":{"exact_title":{"type":"keyword"}}})).unwrap(),
        ),
        Field::new("_title2", "title"),
        Field::new("item.code", "keyword"),
        Field::new("item%2Ecode", "keyword"),
        Field::raw("from", json!({"type":"text"}))
            .with_copy_targets([None, Some("search"), None, Some("suggest")].into_iter().flatten()),
    ]);
    let body = Analysis::default().index_body(&props, 1, 0);
    let mapping = &body["mappings"]["properties"];
    let defs = &body["settings"]["analysis"];
    let name = props.resolve("person.name").unwrap().0;
    assert!(name.names("person.name").contains(&"person.name.name_text".to_owned()));
    for (field, min, max) in [("person.name", 2, 3), ("last", 4, 6)] {
        let analyzer = mapping[field]["analyzer"].as_str().unwrap();
        let filter = defs["analyzer"][analyzer]["filter"][0].as_str().unwrap();
        assert_eq!(defs["filter"][filter]["min_gram"], min);
        assert_eq!(defs["filter"][filter]["max_gram"], max);
    }
    assert_eq!(mapping["_title"]["analyzer"], "exact_title");
    assert!(!mapping["_title2"]["analyzer"].as_str().unwrap().starts_with('_'));
    assert!(!mapping["item.code"]["normalizer"].as_str().unwrap().contains('.'));
    assert_ne!(mapping["item.code"]["normalizer"], mapping["item%2Ecode"]["normalizer"]);
    assert_eq!(mapping["from"]["copy_to"], json!(["search", "suggest"]));
}

#[test]
// PHP MappingsAddressedTest::test_contract_mappings_accept_the_raw_named_argument
// PHP MappingsAddressedTest::test_dynamic_template_keeps_its_numeric_name_and_empty_runtime_definition
// PHP MappingsAddressedTest::test_mappings_restore_their_own_object_maps
// PHP MappingsAddressedTest::test_mapping_restores_nested_json_objects
// PHP MappingsAddressedTest::test_restored_mapping_keeps_the_embeddings_tree
// PHP MappingsAddressedTest::test_implicit_text_field_uses_the_restored_default_search_analyzer
// PHP MappingsAddressedTest::test_restored_query_uses_the_search_time_analyzer
// PHP MappingsAddressedTest::a_field_query_uses_its_search_analyzer
// PHP MappingsAddressedTest::test_builtin_field_analyzer_without_index_settings
fn restored_mapping_envelope_preserves_metadata_and_search_analysis() {
    let index = json!({
        "settings":{"index":{"analysis":{"analyzer":{"default_search":{"type":"keyword"}}}}},
        "mappings":{
            "_meta":{"owner":"films"},
            "dynamic_templates":[{"0":{"match_mapping_type":"long","runtime":{}}}],
            "properties":{
                "title":{"type":"text"},
                "body":{"type":"text","analyzer":"simple"},
                "a":{"type":"text","analyzer":"standard","search_analyzer":"whitespace"},
                "sku":{"type":"keyword"},
                "cast":{"type":"nested","properties":{
                    "address":{"type":"ip","meta":{"0":"primary"}},
                    "name":{"type":"text","fields":{"exact":{"type":"keyword","ignore_above":32}}}
                }},
                "_embeddings":{"type":"object","properties":{
                    "title":{"type":"object","properties":{"embed":{"type":"dense_vector","dims":4,"index_options":{"type":"hnsw","m":16}}}}
                }}
            }
        }
    });
    let restored = Mappings::from_raw(&index).unwrap();
    assert_eq!(restored.to_raw(Engine::Elasticsearch), index["mappings"]);
    assert_eq!(restored.properties.resolve("sku").unwrap().0.kind(), "keyword");
    for (name, analyzer) in [("title", "default_search"), ("body", "simple"), ("a", "whitespace")] {
        assert_eq!(
            restored
                .properties
                .resolve(name)
                .unwrap()
                .0
                .search_analyzer(&restored.analysis),
            analyzer
        );
    }
    assert_eq!(
        restored
            .properties
            .resolve("cast.name")
            .unwrap()
            .0
            .exact_name("cast.name")
            .as_deref(),
        Some("cast.name.exact")
    );
    assert_eq!(
        restored
            .properties
            .resolve("_embeddings.title.embed")
            .unwrap()
            .0
            .mapping_options()["index_options"]["m"],
        16
    );
    let mut search = Search::new(&restored.properties);
    search.query("Hello");
    let query = search.make_search().unwrap().to_string();
    for analyzer in ["default_search", "simple", "whitespace"] {
        assert!(query.contains(&format!(r#""analyzer":"{analyzer}""#)), "{query}");
    }
}

#[test]
// PHP MappingsAddressedTest::test_flat_object_uses_each_engines_mapping
// PHP MappingsAddressedTest::test_flat_object_lists_keep_numeric_object_members
// PHP MappingsAddressedTest::test_literal_dotted_source_validation
// PHP MappingsAddressedTest::test_scalar_fields_reject_objects_in_document_lists
// PHP MappingsAddressedTest::test_object_lists_skip_null_records
// PHP MappingsAddressedTest::test_ignore_malformed_preserves_invalid_scalars_in_the_document
// PHP MappingsAddressedTest::test_geographic_point_objects_pass_document_validation
// PHP MappingsAddressedTest::test_weighted_completion_inputs_pass_document_validation
fn document_validation_handles_native_objects_and_lists() {
    let props = Properties::new([
        Field::new("attrs", "flat_object"),
        Field::container("item", "object", Properties::new([Field::new("count", "integer")])),
        Field::raw("n", json!({"type":"integer","ignore_malformed":true})),
        Field::new("loc", "geo_point"),
        Field::new("suggest", "completion"),
    ]);
    assert_eq!(props.to_raw_for(Engine::Elasticsearch)["attrs"]["type"], "flattened");
    assert_eq!(props.to_raw_for(Engine::OpenSearch)["attrs"]["type"], "flat_object");
    let doc = json!({"attrs":[{"0":"foo"},{"1":"bar"}],"item":[null,{"count":[[1],null,2]}],
        "n":[false,"bad",2],"loc":{"lat":37.2,"lon":23.1},
        "suggest":["Star Trek",{"input":"Star Wars","weight":0}]
    });
    assert!(props.validate_document(&doc).is_ok());
    for (name, bad) in [
        ("item.count", json!("many")),
        ("item.count", json!([{"value":2}])),
        ("n", json!({"bad":1})),
        ("suggest", json!({"input":[8],"weight":1})),
    ] {
        assert!(
            props
                .validate_document(&json!({(name):bad}))
                .unwrap_err()
                .contains(name)
        );
    }
}

#[test]
// PHP MappingsAddressedTest::a_combo_field_has_a_type
// PHP MappingsAddressedTest::test_literal_dot_in_combo_destination
// PHP MappingsAddressedTest::test_restored_combo_fields_still_populate_documents
fn combo_paths_and_sources_survive_mapping_restore() {
    let props = Properties::new([
        Field::new("title", "text"),
        Field::combo("summary.text", ["title"]),
        Field::container(
            "items",
            "nested",
            Properties::new([Field::new("title", "text"), Field::combo("full.text", ["title"])]),
        ),
    ]);
    assert_eq!(props.resolve("summary.text").unwrap().0.ty(), "combo");
    let raw = Analysis::default().index_body(&props, 1, 0);
    assert!(raw["mappings"]["properties"].get("summary.text").is_none());
    let restored = Mappings::from_raw(&raw).unwrap();
    assert_eq!(restored.to_raw(Engine::Elasticsearch), raw["mappings"]);
    let mut source = json!({"title":"Atlas","items":[{"title":"Dune"},{"title":"Solaris"}]});
    restored.properties.populate_combos(&mut source);
    assert_eq!(source["summary.text"], "Atlas");
    assert_eq!(source["items"][0]["full.text"], "Dune");
    assert_eq!(source["items"][1]["full.text"], "Solaris");
}

fn engine_index(label: &str) -> (sigmie::engine::Client, String) {
    use std::time::{SystemTime, UNIX_EPOCH};

    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").expect("Set SIGMIE_TEST_ELASTICSEARCH");
    let client = sigmie::engine::Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    (client, format!("sigmie-map-{label}-{}-{nanos}", std::process::id()))
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP FromRawTest::a_builtin_default_analyzer_is_read_from_elasticsearch
// PHP FromRawTest::analysis_from_raw
// PHP FromRawTest::analysis_default_analyzer
// PHP FromRawTest::char_filters
// PHP FromRawTest::pattern_tokenizer
// PHP FromRawTest::whitespace_tokenizer
// PHP FromRawTest::analysis_tokenizer
// PHP FromRawTest::settings
// PHP FromRawTest::mapping_properties
// PHP FromRawTest::mappings
// PHP FromRawTest::text_properties_analyzers
// PHP MappingsTest::raw_index_is_restored_from_elasticsearch_payload
// PHP MappingsTest::range_field_types
async fn raw_engine_mapping_and_settings_restore_as_typed_fields() {
    use sigmie::engine::{Document, Refresh};
    let (client, base) = engine_index("from-raw");
    let properties = Properties::new([
        Field::new("title", "search_as_you_type"),
        Field::new("content", "text").with_analyzer(
            "custom",
            Analysis::from_raw(json!({"analyzer":{"custom":{"tokenizer":"whitespace"}}})).unwrap(),
        ),
        Field::new("adults", "integer"),
        Field::new("price", "float"),
        Field::new("created_at", "date"),
        Field::new("is_valid", "boolean"),
        Field::container(
            "user",
            "object",
            Properties::new([Field::new("name", "search_as_you_type")]),
        ),
        Field::new("integer_range", "integer_range"),
        Field::new("float_range", "float_range"),
        Field::new("long_range", "long_range"),
        Field::new("double_range", "double_range"),
        Field::new("date_range", "date_range"),
        Field::new("ip_range", "ip_range"),
    ]);
    for (name, ty) in [
        ("foo_tokenizer", "pattern"),
        ("words", "whitespace"),
        ("foo_word_boundaries", "standard"),
        ("default", "english"),
    ] {
        let index = format!("{base}-{ty}");
        let mut analysis = Analysis::default();
        if ty == "english" {
            analysis.register(Component::Analyzer, "default", json!({"type":"english"}));
        } else {
            let tokenizer = if ty == "pattern" {
                json!({"type":"pattern","pattern":"/bar/"})
            } else {
                json!({"type":ty})
            };
            let mut pipeline = analysis.pipeline("default");
            pipeline.tokenizer(name, tokenizer);
            pipeline
                .char_filter("map", json!({"type":"mapping","mappings":["a => b"]}))
                .unwrap();
            pipeline
                .char_filter("html_strip", json!({"type":"html_strip"}))
                .unwrap();
        }
        let body = analysis.index_body(&properties, 1, 0);
        client.put_index(&index, &body).await.unwrap();
        let data = client.get_index(&index).await.unwrap().unwrap();
        let restored = Mappings::from_raw(&data[&index]).unwrap();
        let query = if ty == "english" {
            client
                .collection(&index)
                .with_properties(restored.properties.clone())
                .with_refresh(Refresh::WaitFor)
                .add(Document::new(json!({"title":"Raw index coverage"})).with_id("matching"))
                .await
                .unwrap();
            let mut search = Search::new(&restored.properties);
            search.fields = Some(vec!["title".into()]);
            search.query("Raw index");
            Some(search.execute(&client, &index).await.unwrap())
        } else {
            None
        };
        client.delete_index(&index).await.unwrap();
        assert_eq!(data[&index]["settings"]["index"]["number_of_shards"], "1");
        assert_eq!(data[&index]["settings"]["index"]["number_of_replicas"], "0");
        let default = restored.analysis.component(Component::Analyzer, "default").unwrap();
        if ty == "english" {
            assert_eq!(default, &json!({"type":"english"}));
            assert_eq!(query.unwrap()["hits"][0]["_id"], "matching");
        } else {
            assert_eq!(default["tokenizer"], name);
            assert_eq!(default["char_filter"], json!(["map", "html_strip"]));
            let tokenizer = restored.analysis.component(Component::Tokenizer, name).unwrap();
            assert_eq!(tokenizer["type"], ty);
            if ty == "pattern" {
                assert_eq!(tokenizer["pattern"], "/bar/");
            }
            assert_eq!(
                restored.analysis.component(Component::CharFilter, "map").unwrap()["mappings"],
                json!(["a => b"])
            );
            assert_eq!(
                restored
                    .analysis
                    .component(Component::CharFilter, "html_strip")
                    .unwrap()["type"],
                "html_strip"
            );
        }
        for (field, ty) in [
            ("user", "object"),
            ("user.name", "search_as_you_type"),
            ("title", "search_as_you_type"),
            ("content", "text"),
            ("adults", "integer"),
            ("price", "float"),
            ("created_at", "date"),
            ("is_valid", "boolean"),
            ("integer_range", "integer_range"),
            ("float_range", "float_range"),
            ("long_range", "long_range"),
            ("double_range", "double_range"),
            ("date_range", "date_range"),
            ("ip_range", "ip_range"),
        ] {
            assert_eq!(restored.properties.resolve(field).unwrap().0.ty(), ty);
        }
        assert_eq!(
            restored
                .properties
                .resolve("title")
                .unwrap()
                .0
                .search_analyzer(&restored.analysis),
            "default"
        );
        assert_eq!(
            restored
                .properties
                .resolve("content")
                .unwrap()
                .0
                .search_analyzer(&restored.analysis),
            "custom"
        );
    }
}

#[test]
// PHP MappingsAddressedTest::test_builder_vector_preserves_user_metadata
// PHP MappingsAddressedTest::test_converting_a_stored_vector_retains_its_metadata
// PHP MappingsAddressedTest::test_dense_vector_numeric_metadata_encodes_a_named_map
// PHP MappingsAddressedTest::test_dense_vector_round_trip_preserves_byte_storage
// PHP MappingsAddressedTest::test_direct_vector_mapping_keeps_its_dimensions
// PHP MappingsAddressedTest::test_direct_vector_restore_preserves_and_updates_metadata
// PHP MappingsAddressedTest::test_driver_conversion_preserves_the_nested_vector_path
// PHP MappingsAddressedTest::test_explicit_knn_vector_uses_the_selected_engine
// PHP MappingsAddressedTest::test_explicit_nested_vector_has_an_unindexed_child
// PHP MappingsAddressedTest::test_opensearch_keeps_metadata_when_converting_a_builder_vector
// PHP MappingsAddressedTest::test_opensearch_omits_unset_hnsw_parameters
// PHP MappingsAddressedTest::test_opensearch_reads_the_vector_space_from_the_field
// PHP MappingsAddressedTest::test_restored_opensearch_mapping_preserves_native_vector_options
// PHP MappingsAddressedTest::test_stored_bit_vectors_default_to_euclidean_similarity
// PHP MappingsAddressedTest::test_unset_dense_vector_graph_options_use_engine_defaults
// PHP MappingsAddressedTest::test_vector_documents_validate_the_whole_mapped_vector
fn mapped_vectors_keep_dimensions_storage_and_engine_options() {
    use sigmie::semantic::Similarity;

    let meta = || json!({"0":"catalog","source":"catalog"}).as_object().unwrap().clone();
    let props = Properties::new([
        Field::vector("features", 2).with_metadata(meta()),
        Field::nested_vector("chunks", 8),
        Field::raw(
            "byte",
            json!({"type":"dense_vector","dims":16,"index":false,"element_type":"byte"}),
        ),
        Field::raw("bit", json!({"type":"dense_vector","dims":16,"element_type":"bit"})),
        Field::raw(
            "native",
            json!({
                "type":"knn_vector","dimension":2,"data_type":"BYTE","meta":{"source":"old"},
                "method":{"engine":"lucene","name":"hnsw","space_type":"l2","parameters":[]}
            }),
        ),
        Field::raw(
            "inner",
            json!({"type":"knn_vector","dimension":2,"space_type":"innerproduct"}),
        ),
        Field::raw("default", json!({"type":"knn_vector","dimension":2})),
        Field::container(
            "items",
            "nested",
            Properties::new([Field::container(
                "details",
                "object",
                Properties::new([Field::vector("embedding", 2), Field::nested_vector("chunks", 2)]),
            )]),
        ),
    ]);
    let es = props.to_raw_for(Engine::Elasticsearch);
    let os = props.to_raw_for(Engine::OpenSearch);
    assert_eq!(es["features"], props.to_raw()["features"]);
    assert_eq!(es["features"]["dims"], 2);
    assert!(es["features"].get("index_options").is_none());
    assert_eq!(es["chunks"]["properties"]["vector"]["index"], false);
    assert_eq!(es["native"]["type"], "dense_vector");
    assert_eq!(es["native"]["dims"], 2);
    assert_eq!(es["native"]["element_type"], "byte");
    assert_eq!(es["native"]["similarity"], "l2_norm");
    assert_eq!(es["native"]["meta"]["source"], "old");
    assert_eq!(es["inner"]["similarity"], "max_inner_product");
    assert_eq!(
        es["byte"],
        json!({"type":"dense_vector","dims":16,"index":false,"element_type":"byte"})
    );
    assert_eq!(os["features"]["type"], "knn_vector");
    assert_eq!(os["features"]["dimension"], 2);
    assert_eq!(os["features"]["meta"], json!(meta()));
    assert!(os["features"]["method"].get("parameters").is_none());
    assert_eq!(os["native"]["data_type"], "BYTE");
    assert_eq!(os["native"]["method"]["parameters"], json!({}));

    let converted = Properties::from_raw(&os);
    for path in ["items.details.embedding", "items.details.chunks"] {
        assert_eq!(converted.resolve(path).unwrap().1, Some("items"));
    }
    assert_eq!(
        props.resolve("inner").unwrap().0.vector_similarity(),
        Some(Similarity::DotProduct)
    );
    assert_eq!(
        props.resolve("default").unwrap().0.vector_similarity(),
        Some(Similarity::Euclidean)
    );
    assert_eq!(
        props.resolve("bit").unwrap().0.vector_similarity(),
        Some(Similarity::Euclidean)
    );
    let native = converted.resolve("native").unwrap().0.clone().with_metadata(meta());
    assert_eq!(native.to_raw()["meta"], json!({"0":"catalog","source":"catalog"}));
    assert!(props.validate_document(&json!({"features":[0,1]})).is_ok());
    assert!(props.validate_document(&json!({"features":[1]})).is_err());

    for options in [json!({"ef_construction":80}), json!({"m":16}), json!({})] {
        let field = Field::raw("v", json!({"type":"dense_vector","dims":2,"index_options":options}));
        let mapping = Properties::new([field]).to_raw_for(Engine::OpenSearch);
        let actual = mapping["v"]["method"]
            .get("parameters")
            .cloned()
            .unwrap_or_else(|| json!({}));
        assert_eq!(actual, options);
    }
}

#[test]
// PHP MappingsAddressedTest::test_restored_semantic_fields_keep_their_vector_definitions
// PHP MappingsAddressedTest::test_semantic_definition_restores_graph_options
// PHP MappingsAddressedTest::an_accuracy_7_field_keeps_a_null_api
// PHP MappingsAddressedTest::accuracy_7_nested_vector_omits_hnsw_index
// PHP MappingsAddressedTest::test_numeric_semantic_names_survive_field_discovery
fn semantic_metadata_restores_provider_strategy_and_graph_options() {
    use sigmie::semantic::{FieldKind, Similarity, Strategy};

    let raw = json!({
        "mappings":{
            "properties":{"items":{"type":"nested","properties":{"0.hero":{"type":"text","meta":{"type":"image"}}}},
                "_embeddings":{"type":"object","properties":{"items":{"type":"nested","properties":{"0.hero":{"properties":{"vector":{"type":"dense_vector","dims":32}}}}}}}},
            "_meta":{"_sigmie_fields":{"version":1,"fields":[{"path":"items.0.hero","vectors":[
                {"accuracy":1,"dimensions":32,"api":"clip","m":16,"ef_construction":40,"index_type":"hnsw","field_type":"image"},
                {"accuracy":1,"dimensions":32,"api":"other-clip","field_type":"image"},
                {"accuracy":7,"dimensions":64,"similarity":"dot_product","api":null,"search_api":"query","boosted_by":"priority","normalize":false,"field_type":"image"}
            ]}]}}
        }
    });
    let restored = Mappings::from_raw(&raw).unwrap();
    let fields = restored.semantic_fields().unwrap();
    assert_eq!(fields.len(), 1);
    let field = &fields[0];
    assert_eq!(field.path, "items.0.hero");
    assert_eq!(field.kind, FieldKind::Image);
    assert_eq!(field.vectors[0].api.as_deref(), Some("clip"));
    assert_eq!(field.vectors[0].m, Some(16));
    assert_eq!(field.vectors[0].ef_construction, Some(40));
    let exact = &field.vectors[2];
    assert_eq!(exact.strategy(), Strategy::ScriptScore);
    assert_eq!(exact.api, None);
    assert_eq!(exact.search_api.as_deref(), Some("query"));
    assert_eq!(exact.similarity, Some(Similarity::DotProduct));
    assert_eq!(exact.boosted_by.as_deref(), Some("priority"));
    assert!(!exact.normalize);
    let mapping = exact.mapping(&field.kind, Engine::Elasticsearch).unwrap();
    assert_eq!(mapping["properties"]["vector"]["index"], false);
    assert!(mapping["properties"]["vector"].get("index_options").is_none());
    assert_eq!(restored.to_raw(Engine::Elasticsearch), raw["mappings"]);
}

#[test]
// PHP MappingsAddressedTest::test_completion_mapping_preserves_indexing_options
// PHP MappingsAddressedTest::test_completion_mapping_preserves_a_search_only_analyzer
// PHP MappingsAddressedTest::test_completion_round_trip_keeps_numeric_metadata_names
// PHP MappingsAddressedTest::test_source_fields_still_copy_to_completion_after_mapping_restore
// PHP MappingsAddressedTest::test_restored_search_as_you_type_queries_its_configured_shingles
// PHP MappingsAddressedTest::test_restored_shingle_count_controls_prefix_query_fields
// PHP MappingsAddressedTest::test_restored_text_prefixes_allow_the_native_default_minimum
// PHP MappingsTest::field_mapping_from_raw_flat_object
// PHP MappingsTest::range_field_mapping_from_raw
fn native_completion_prefix_and_range_fields_restore() {
    let raw = json!({
        "title":{"type":"text","index_prefixes":{"max_chars":8},"copy_to":["suggest"]},
        "slug":{"type":"keyword","copy_to":"suggest"},
        "suggest":{"type":"completion","preserve_separators":false,"preserve_position_increments":false,
            "max_input_length":80,"search_analyzer":"whitespace","meta":{"0":"catalog","type":"title"},
            "contexts":[{"name":"genre","type":"category","path":"genre"}]},
        "meta":{"type":"flat_object"},
        "age":{"type":"integer_range"},"price":{"type":"double_range"},
        "date":{"type":"date_range"},"ip":{"type":"ip_range"},
        "body":{"type":"search_as_you_type","max_shingle_size":4}
    });
    let props = Properties::from_raw(&raw);
    let mut expected = raw.clone();
    expected["title"]["index_prefixes"]["min_chars"] = json!(2);
    assert_eq!(props.to_raw(), expected);
    assert_eq!(props.resolve("meta").unwrap().0.ty(), "flat_object");
    let mut search = Search::new(&props);
    search.fields = Some(vec!["body".into()]);
    search.query("running");
    let request = search.make_search().unwrap().to_string();
    assert!(
        request.contains(r#""fields":["body","body._2gram","body._3gram","body._4gram"]"#),
        "{request}"
    );
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP ComboFieldTest::combo_field_combines_multiple_text_fields
// PHP ComboFieldTest::combo_field_with_array_values
async fn live_collections_write_restored_combos_and_search_their_vectors() {
    use sigmie::{
        engine::{Document, Refresh},
        semantic::{
            EmbedInput, EmbeddingMode, EmbeddingProvider, ProviderFuture, SemanticField, SemanticInput, SemanticQuery,
            SemanticSearch, VectorField, embedding_mapping,
        },
    };
    use std::{collections::HashMap, sync::Arc};

    struct Provider;
    impl EmbeddingProvider for Provider {
        fn max_batch_size(&self) -> usize {
            8
        }
        fn embed_batch<'a>(&'a self, texts: &'a [EmbedInput], _: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async move {
                Ok(texts
                    .iter()
                    .map(|input| {
                        let mut vector = vec![0.0; input.dimensions.unwrap()];
                        vector[0] = 1.0;
                        vector
                    })
                    .collect())
            })
        }
    }

    let (client, base) = engine_index("combo");
    let provider = Arc::new(Provider);
    for (name, sources, params) in [
        (
            "fulltext",
            ["name", "category", "brand"],
            vec![
                (
                    json!({"name":"Laptop","category":"Electronics","brand":"Apple"}),
                    "Laptop Electronics Apple",
                ),
                (
                    json!({"name":"Smartphone","category":"Mobile","brand":"Samsung"}),
                    "Smartphone Mobile Samsung",
                ),
            ],
        ),
        (
            "searchable",
            ["title", "tags", "description"],
            vec![(
                json!({"title":"MacBook Pro","tags":["laptop","apple","professional"],"description":"High performance laptop for developers"}),
                "MacBook Pro laptop apple professional High performance laptop for developers",
            )],
        ),
    ] {
        let index = format!("{base}-{name}");
        let mut props = Properties::new(sources.map(|name| Field::new(name, "text")));
        props.insert(Field::combo(name, sources));
        let level = if name == "fulltext" { 1 } else { 2 };
        let field = SemanticField::new(name, [VectorField::accuracy(level, 384).unwrap()]);
        let mut body = Analysis::default().index_body(&props, 1, 0);
        body["mappings"]["properties"]["_embeddings"] =
            embedding_mapping(std::slice::from_ref(&field), Engine::Elasticsearch).unwrap();
        body["mappings"]["_meta"]["_sigmie_fields"]["fields"][0]["vectors"] =
            json!([{"accuracy":level,"dimensions":384}]);
        client.put_index(&index, &body).await.unwrap();
        let data = client.get_index(&index).await.unwrap().unwrap();
        let restored = Mappings::from_raw(&data[&index]).unwrap();
        let fields = restored.semantic_fields().unwrap();
        let collection = client
            .collection(&index)
            .with_properties(restored.properties.clone())
            .with_semantic_fields(fields.clone())
            .with_refresh(Refresh::WaitFor)
            .with_embedding_provider("default", provider.clone());
        let documents: Vec<_> = params
            .iter()
            .enumerate()
            .map(|(i, (source, _))| Document::new(source.clone()).with_id(i.to_string()))
            .collect();
        collection.merge(&documents).await.unwrap();
        let ids: Vec<_> = documents.iter().map(|doc| doc.id.as_deref().unwrap()).collect();
        let stored = collection.get_many(&ids).await.unwrap();

        let mut search = Search::new(&restored.properties);
        search.no_keyword_search = true;
        search.size = params.len();
        let request = SemanticSearch::default()
            .make_request(
                &search,
                &fields,
                &[SemanticQuery::new(SemanticInput::Text("Apple computer".into()))],
                &HashMap::from([("default".to_owned(), provider.as_ref() as &dyn EmbeddingProvider)]),
                &mut HashMap::new(),
                false,
            )
            .await
            .unwrap();
        let response = client.search(&index, &request).await.unwrap();
        client.delete_index(&index).await.unwrap();
        assert_eq!(stored.len(), params.len());
        for (document, (_, expected)) in stored.iter().zip(params) {
            assert_eq!(document.source[name], expected);
            assert!(document.source["_embeddings"][name].is_object());
        }
        assert_eq!(response.raw()["hits"]["total"]["value"], stored.len());
        assert_eq!(response.raw()["hits"]["hits"].as_array().unwrap().len(), stored.len());
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP MappingsTest::test_dotted_combo_sources_survive_replaying_a_live_mapping
// PHP MappingsTest::test_dynamic_template_multifield_keeps_its_numeric_name
// PHP MappingsTest::test_native_multifield_with_a_numeric_name_survives_mapping_restore
// PHP MappingsTest::test_replaying_a_semantic_mapping_keeps_stored_vector_metadata
async fn live_replay_keeps_dynamic_templates_combo_sources_and_vector_metadata() {
    use sigmie::engine::{Document, Refresh};
    let (client, source) = engine_index("replay");
    let copy = format!("{source}-copy");
    let props = Properties::new([
        Field::container(
            "item",
            "object",
            Properties::new([Field::new("name", "text"), Field::combo("display.label", ["name"])]),
        ),
        Field::raw("review", json!({"type":"text","fields":{"0":{"type":"keyword"}}})),
    ]);
    let mut body = Analysis::default().index_body(&props, 1, 0);
    body["mappings"]["dynamic_templates"] = json!([{"labels":{
        "match":"label_*","mapping":{"type":"keyword","fields":{"0":{"type":"keyword"}}}
    }}]);
    body["mappings"]["properties"]["_embeddings"]["properties"]["title"] = json!({
        "type":"object","properties":{"vector":{"type":"dense_vector","dims":4,"index":false,"meta":{"owner":"catalog"}}}
    });
    client.put_index(&source, &body).await.unwrap();
    client
        .collection(&source)
        .with_properties(props)
        .with_refresh(Refresh::WaitFor)
        .add(Document::new(json!({"item":{"name":"Mars"}})))
        .await
        .unwrap();
    let data = client.get_index(&source).await.unwrap().unwrap();
    let first = Mappings::from_raw(&data[&source]).unwrap();
    client
        .put_index(
            &copy,
            &json!({
                "settings":{"number_of_replicas":0},"mappings":first.to_raw(Engine::Elasticsearch)
            }),
        )
        .await
        .unwrap();
    let data = client.get_index(&copy).await.unwrap().unwrap();
    let replayed = Mappings::from_raw(&data[&copy]).unwrap();
    let collection = client
        .collection(&copy)
        .with_properties(replayed.properties.clone())
        .with_refresh(Refresh::WaitFor);
    collection
        .add(Document::new(
            json!({"item":{"name":"Venus"},"label_status":"Open","review":"Open"}),
        ))
        .await
        .unwrap();
    for (field, value) in [
        ("item.display.label", "venus"),
        ("label_status.0", "Open"),
        ("review.0", "Open"),
    ] {
        assert_eq!(
            client
                .count(&copy, Some(&json!({"term":{(field):value}})))
                .await
                .unwrap(),
            1
        );
    }
    client.delete_index(&copy).await.unwrap();
    client.delete_index(&source).await.unwrap();
    let vector = replayed.properties.resolve("_embeddings.title.vector").unwrap().0;
    assert_eq!(vector.to_raw()["meta"], json!({"owner":"catalog"}));
}

#[test]
// PHP MappingsAddressedTest::a_nested_semantic_field_is_a_nested_embeddings_object
// PHP MappingsAddressedTest::embeddings_property_reads_the_embeddings_object
// PHP MappingsAddressedTest::test_each_semantic_model_has_its_own_storage_field
// PHP MappingsAddressedTest::test_numeric_embeddings_tree_segments_are_field_names
// PHP MappingsAddressedTest::test_vector_accuracy_accepts_768_dimensions
// PHP MappingsAddressedTest::test_vector_accuracy_scales_with_the_final_dimensions
// PHP MappingsTest::multiple_vectors_per_field
fn semantic_mapping_builds_the_storage_tree_and_scales_graph_options() {
    use sigmie::semantic::{SemanticField, VectorField, embedding_mapping};
    let concat = VectorField::accuracy(1, 384).unwrap();
    let exact = VectorField::accuracy(7, 384).unwrap();
    let fields = [
        SemanticField::new("title", [concat.clone()]),
        SemanticField::new("comments.text", [concat.clone()]),
        SemanticField::new("comments.user.name", [concat.clone(), exact]),
        SemanticField::new("8", [concat.clone(), concat]),
    ];
    let storage = embedding_mapping(&fields, Engine::Elasticsearch).unwrap();
    let mapping = Mappings::from_raw(&json!({"properties":{"_embeddings":storage}})).unwrap();
    assert_eq!(
        mapping.properties.resolve("_embeddings.title").unwrap().0.ty(),
        "object"
    );
    let root = &storage["properties"];
    assert!(root.get("comments.text").is_none());
    assert!(root.get("comments.user.name").is_none());
    assert_eq!(
        root["comments"]["properties"]["text"]["properties"]["m15_efc73_dims384_cosine_concat"]["dims"],
        384
    );
    let name = &root["comments"]["properties"]["user"]["properties"]["name"]["properties"];
    assert!(name.get("m15_efc73_dims384_cosine_concat").is_some());
    assert!(name.get("exact_dims384_cosine_script").is_some());
    assert_eq!(root["8"]["properties"].as_object().unwrap().len(), 2);

    let mut vector = VectorField::accuracy(3, 768).unwrap();
    let raw = vector
        .mapping(&sigmie::semantic::FieldKind::Text, Engine::Elasticsearch)
        .unwrap();
    assert_eq!(
        raw["index_options"],
        json!({"type":"hnsw","m":42,"ef_construction":260})
    );
    vector.dimensions = 1536;
    vector.m = Some(32);
    let raw = vector
        .mapping(&sigmie::semantic::FieldKind::Text, Engine::Elasticsearch)
        .unwrap();
    assert_eq!(raw["dims"], 1536);
    assert_eq!(raw["index_options"]["m"], 32);
    assert_eq!(raw["index_options"]["ef_construction"], 367);
}

#[test]
// PHP MappingsAddressedTest::a_date_property_assertion_expects_date
// PHP MappingsAddressedTest::create_keeps_scaled_float_factor_and_date_format
// PHP MappingsAddressedTest::test_engine_date_defaults_survive_restoration
// PHP MappingsAddressedTest::test_calendar_only_fields_write_php_dates_in_the_configured_pattern
// PHP MappingsAddressedTest::test_calendar_formats_keep_the_sign_on_expanded_years
// PHP MappingsAddressedTest::test_epoch_seconds_store_whole_seconds_as_an_integer
// PHP MappingsAddressedTest::test_literal_dotted_date_source
fn restored_date_formats_and_explicit_timestamp_writes() {
    use chrono::{FixedOffset, TimeZone};
    let props = Properties::new([
        Field::new("mass", "scaled_float").with_scaling_factor(1000.),
        Field::new("day", "date").with_date_format("MM/dd/yyyy"),
        Field::raw("native", json!({"type":"date"})),
        Field::container("event", "object", Properties::new([Field::new("day", "date")])),
    ]);
    let props = Properties::from_raw(&props.to_raw());
    assert_eq!(props.resolve("mass").unwrap().0.to_raw()["scaling_factor"], 1000.);
    let day = props.resolve("day").unwrap().0;
    assert_eq!(day.ty(), "date");
    assert_eq!(day.to_raw()["format"], "strict_date_optional_time_nanos||MM/dd/yyyy");
    assert_eq!(
        props.resolve("native").unwrap().0.to_raw()["format"],
        "strict_date_optional_time||epoch_millis"
    );
    let offset = FixedOffset::east_opt(0).unwrap();
    let calendar = Field::raw("calendar", json!({"type":"date","format":"MM/dd/yyyy"}));
    for (year, expected) in [(2024, "02/29/2024"), (10000, "02/29/+10000")] {
        let written = calendar
            .date_for_write(&offset.with_ymd_and_hms(year, 2, 29, 0, 0, 0).unwrap())
            .unwrap();
        assert_eq!(written, expected);
        assert!(calendar.validate(&written).is_ok());
    }
    let epoch = Field::raw("epoch", json!({"type":"date","format":"epoch_second"}));
    assert_eq!(epoch.date_for_write(&offset.timestamp_opt(42, 0).unwrap()).unwrap(), 42);
    let value = props
        .resolve("event.day")
        .unwrap()
        .0
        .date_for_write(&offset.with_ymd_and_hms(2024, 4, 1, 0, 0, 0).unwrap())
        .unwrap();
    let source = json!({"event.day":value});
    assert_eq!(source["event.day"], "2024-04-01");
    assert!(props.validate_document(&source).is_ok());
}

#[test]
// PHP MappingsAddressedTest::test_builder_reset_to_default_analyzer_updates_queries
// PHP MappingsAddressedTest::search_synonyms_false_keeps_the_default_analyzer
// PHP MappingsAddressedTest::test_custom_name_analysis_is_used_for_the_primary_match
// PHP MappingsAddressedTest::test_restored_name_queries_use_the_prefix_subfield_analyzer
// PHP MappingsAddressedTest::test_restored_name_uses_the_mapped_prefix_analyzer
// PHP MappingsAddressedTest::test_replacing_a_text_subfield_registers_only_its_current_analyzer
fn preset_and_subfield_query_analyzers_follow_the_current_definition() {
    let custom = |name: &str| Analysis::from_raw(json!({"analyzer":{(name):{"tokenizer":"whitespace"}}})).unwrap();
    let name = Field::new("author", "name")
        .with_name_grams(2, 3)
        .with_analyzer("author_field_analyzer", custom("author_field_analyzer"));
    let reset = Field::new("body", "text")
        .with_analyzer("old", custom("old"))
        .without_analyzer()
        .search_synonyms(true)
        .search_synonyms(false);
    let replacement = Field::new("profile", "text")
        .with_subfield(Field::new("special", "text").with_analyzer("old", custom("old")))
        .with_subfield(Field::new("special", "text").with_analyzer("new", custom("new")));
    let props = Properties::new([name, reset, replacement]);
    let body = Analysis::default().index_body(&props, 1, 0);
    let analyzers = &body["settings"]["analysis"]["analyzer"];
    assert!(analyzers.get("old").is_none());
    assert!(analyzers.get("new").is_some());
    assert!(analyzers.get("name_text_field_analyzer_2").is_some());
    let restored = Mappings::from_raw(&body).unwrap();
    assert_eq!(
        restored
            .properties
            .resolve("body")
            .unwrap()
            .0
            .search_analyzer(&restored.analysis),
        "default"
    );
    assert_eq!(
        restored
            .properties
            .resolve("author")
            .unwrap()
            .0
            .search_analyzer(&restored.analysis),
        "author_field_analyzer"
    );
    let mut search = Search::new(&restored.properties);
    search.fields = Some(vec!["author".into()]);
    search.query("Ada");
    let request = search.make_search().unwrap();
    let clauses = field_clauses(&request["query"]["bool"]["must"][1]["bool"]["should"][0]);
    assert!(
        clauses
            .iter()
            .any(|clause| clause["match"]["author"]["analyzer"] == "author_field_analyzer"),
        "{request}"
    );
    assert!(
        clauses.iter().any(|clause| {
            clause["match_phrase_prefix"]["author.author_text"]["analyzer"] == "name_text_field_analyzer_2"
        }),
        "{request}"
    );
}

#[test]
// PHP MapTest::char_filter_map
// PHP MapTest::token_filter_map
// PHP MapTest::tokenizer_map
fn caller_supplied_component_type_aliases_restore_native_options() {
    use sigmie::search::analysis::restore_definition;

    let pattern = restore_definition(
        Component::CharFilter,
        &json!({"type":"bar","pattern":"/foo/","replacement":"$1"}),
        Some("pattern_replace"),
    )
    .unwrap();
    assert_eq!(
        pattern,
        json!({"type":"pattern_replace","pattern":"/foo/","replacement":"$1"})
    );
    let tokenizer = restore_definition(
        Component::Tokenizer,
        &json!({"type":"bar","pattern":"/[ ]/"}),
        Some("pattern"),
    )
    .unwrap();
    assert_eq!(tokenizer, json!({"type":"pattern","pattern":"/[ ]/"}));
    let words = restore_definition(
        Component::TokenFilter,
        &json!({"type":"foo","stopwords":["about","after","again"]}),
        Some("stop"),
    )
    .unwrap();
    assert_eq!(words, json!({"type":"stop","stopwords":["about","after","again"]}));
    let external = restore_definition(Component::TokenFilter, &json!({"type":"bar"}), None).unwrap();
    assert_eq!(external, json!({"type":"bar"}));
}

#[test]
// PHP MappingsAddressedTest::test_date_bounds_reject_objects_and_empty_strings
// PHP MappingsAddressedTest::test_geographic_point_lists_accept_missing_entries
// PHP MappingsAddressedTest::test_long_coercion_rejects_surrounding_whitespace
// PHP MappingsAddressedTest::test_long_keyword_terms_respect_indexing_and_normalization
// PHP MappingsAddressedTest::test_flattened_term_limits_skip_unindexed_and_null_leaves
// PHP MappingsAddressedTest::test_flattened_terms_include_the_full_key_and_separator
fn mapping_validation_uses_native_storage_limits() {
    let count = Field::new("count", "long");
    assert!(count.validate(&json!("42")).is_ok());
    assert!(count.validate(&json!(" 42")).is_err());
    let time = Field::raw("time", json!({"type":"date_range","format":"epoch_millis"}));
    for bound in [json!({}), json!("")] {
        assert!(time.validate(&json!({"gte":bound})).is_err());
    }
    let position = Field::new("location", "geo_point");
    assert!(position.validate(&json!([null,{"lat":48.8,"lon":2.4},null])).is_ok());

    let long = "a".repeat(32767);
    for options in [
        json!({"index":false,"doc_values":false}),
        json!({"normalizer":"custom"}),
        json!({"ignore_above":32}),
    ] {
        let mut options = options;
        options["type"] = json!("keyword");
        assert!(Field::raw("tag", options).validate(&json!(long)).is_ok());
    }
    assert!(
        Field::raw("tag", json!({"type":"keyword"}))
            .validate(&json!(long))
            .is_err()
    );
    let flat = Field::new("metadata", "flat_object");
    assert!(flat.validate(&json!({"tag":long})).is_err());
    assert!(flat.validate(&json!({"tag":null})).is_ok());
    let disabled = Field::raw("metadata", json!({"type":"flattened","index":false,"doc_values":false}));
    assert!(disabled.validate(&json!({"tag":long})).is_ok());
    let value = "a".repeat(32762);
    assert!(flat.validate(&json!({"ab":{"c":value}})).is_err());
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP MappingsTest::address_analyze
// PHP MappingsTest::case_sensitive_keyword_mapping
// PHP MappingsTest::keyword_mapping
// PHP MappingsTest::normalizer
// PHP MappingsTest::builtin_normalizer_filters_are_restored_from_elasticsearch_settings
// PHP MappingsTest::category
// PHP MappingsTest::category_prefix
// PHP MappingsTest::email
// PHP MappingsTest::searchable_number
// PHP MappingsTest::sort_sentense
// PHP MappingsTest::year
// PHP MappingsTest::class_meta
async fn live_mapping_presets_keep_their_analyzers_normalizers_and_queries() {
    use sigmie::engine::{Document, Refresh};

    let (client, index) = engine_index("presets");
    let props = Properties::new([
        Field::new("category", "category"),
        Field::new("id", "id"),
        Field::new("path", "path"),
        Field::new("tag", "keyword"),
        Field::new("case_code", "case_sensitive_keyword"),
        Field::new("address", "address"),
        Field::new("email", "email"),
        Field::new("body", "html"),
        Field::new("description", "long_text"),
        Field::new("author", "name"),
        Field::new("number", "searchable_number"),
        Field::new("title", "title"),
        Field::new("tags", "tags"),
        Field::new("price", "price"),
        Field::new("year", "searchable_number"),
        Field::raw("folded", json!({"type":"keyword","normalizer":"folded_keyword"})),
        Field::raw("upper", json!({"type":"keyword","normalizer":"upper_keyword"})),
        Field::raw("digits", json!({"type":"keyword","normalizer":"digit_keyword"})),
    ]);
    let mut analysis = Analysis::default();
    analysis.register(
        Component::CharFilter,
        "dash_to_space",
        sigmie::search::analysis::mapping_filter(&[("-", " ")]),
    );
    analysis.normalizer("folded_keyword", &["dash_to_space"], &["lowercase", "asciifolding"]);
    analysis.normalizer("upper_keyword", &[], &["uppercase"]);
    analysis.normalizer("digit_keyword", &[], &["decimal_digit"]);
    let body = analysis.index_body(&props, 1, 0);
    client.put_index(&index, &body).await.unwrap();
    let collection = client
        .collection(&index)
        .with_properties(props)
        .with_refresh(Refresh::WaitFor);
    let docs = [
        json!({"title":"Where","category":"drama","tag":"Books","case_code":"Abcd","email":"john.doe@gmail.com",
            "number":"9999999","year":"1821","folded":"Café","upper":"books","digits":"١٢٣"}),
        json!({"title":"there","category":"drama","tag":"BOOKS","email":"marc@hotmail.com","number":"2353051500","year":"1821"}),
        json!({"title":"Alpha","category":"DTM","tag":"Music","email":"phill.braun@outlook.com","number":"0020020202","year":"1947"}),
        json!({"title":"beta","category":"action","year":"2027"}),
    ].into_iter().enumerate().map(|(i,source)| Document::new(source).with_id(i.to_string())).collect::<Vec<_>>();
    collection.merge(&docs).await.unwrap();
    let analyzer = client
        .analyze(
            &index,
            &json!({
                "analyzer":"address_field_analyzer","text":"Hohn Doe 28, 58511"
            }),
        )
        .await
        .unwrap();
    let raw = client.get_index(&index).await.unwrap().unwrap();
    let mapped = Mappings::from_raw(&raw[&index]).unwrap();
    let mut outputs = Vec::new();
    for (field, input) in [
        ("category", "dra"),
        ("category", "DT"),
        ("tag", "books"),
        ("case_code", "abcd"),
        ("email", "doe"),
        ("email", ".com"),
        ("email", "bra"),
        ("number", "999"),
        ("number", "2353151500"),
        ("year", "1821"),
    ] {
        let mut search = Search::new(&mapped.properties);
        if input == "2353151500" {
            search.typo_fields.push("number".into());
        }
        search.fields = Some(vec![field.into()]);
        search.query(input);
        outputs.push(search.execute(&client, &index).await.unwrap());
    }
    let mut search = Search::new(&mapped.properties);
    search.sort = "title:asc".into();
    let sorted = search.execute(&client, &index).await.unwrap();
    let mut normalized = Vec::new();
    for (field, input) in [("folded", "cafe"), ("upper", "BOOKS"), ("digits", "123")] {
        normalized.push(
            client
                .count(&index, Some(&json!({"term":{(field):input}})))
                .await
                .unwrap(),
        );
    }
    client.delete_index(&index).await.unwrap();

    let tokens = analyzer["tokens"]
        .as_array()
        .unwrap()
        .iter()
        .map(|token| token["token"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(tokens, ["hohn", "doe", "28", "58511"]);
    let totals: Vec<_> = outputs.iter().map(|output| output["total"].as_u64().unwrap()).collect();
    assert_eq!(totals, [2, 1, 2, 0, 1, 3, 1, 1, 1, 2]);
    assert_eq!(outputs[4]["hits"][0]["_source"]["email"], "john.doe@gmail.com");
    assert_eq!(outputs[7]["hits"][0]["_source"]["number"], "9999999");
    assert_eq!(outputs[8]["hits"][0]["_source"]["number"], "2353051500");
    assert_eq!(sorted["hits"][0]["_source"]["title"], "Alpha");
    assert_eq!(sorted["hits"][1]["_source"]["title"], "beta");
    assert_eq!(normalized, [1, 1, 1]);
    let analysis = &mapped.analysis;
    for (name, filters) in [
        ("tag_field_normalizer", json!(["lowercase"])),
        ("folded_keyword", json!(["lowercase", "asciifolding"])),
        ("upper_keyword", json!(["uppercase"])),
        ("digit_keyword", json!(["decimal_digit"])),
    ] {
        assert_eq!(
            analysis.component(Component::Normalizer, name).unwrap()["filter"],
            filters
        );
    }
    assert_eq!(
        analysis.component(Component::Normalizer, "folded_keyword").unwrap()["char_filter"],
        json!(["dash_to_space"])
    );
    for (field, kind) in [
        ("body", "h_t_m_l"),
        ("category", "category"),
        ("id", "identifier"),
        ("email", "email"),
        ("case_code", "case_sensitive_keyword"),
        ("description", "long_text"),
        ("title", "title"),
        ("address", "address"),
        ("path", "path"),
        ("tags", "tags"),
        ("price", "price"),
        ("author", "name"),
        ("number", "searchable_number"),
    ] {
        assert_eq!(
            mapped.properties.resolve(field).unwrap().0.mapping_options()["meta"]["type"],
            kind
        );
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
// PHP MappingsTest::test_converting_an_opensearch_inner_product_vector_keeps_nonunit_values_valid
async fn converted_native_inner_product_vectors_are_queryable_on_both_engines() {
    use sigmie::engine::{BulkOperation, Client, Refresh};

    let (elastic, index) = engine_index("vector");
    let endpoint = std::env::var("SIGMIE_TEST_OPENSEARCH").expect("Set SIGMIE_TEST_OPENSEARCH");
    let open = Client::new(&endpoint, Engine::OpenSearch).unwrap();
    let props = Properties::from_raw(&json!({"coordinates":{
        "type":"knn_vector","dimension":2,
        "method":{"name":"hnsw","engine":"lucene","space_type":"innerproduct"}
    }}));
    for client in [&elastic, &open] {
        let engine = client.engine();
        let body = Analysis::default().try_index_body_for(&props, 1, 0, engine).unwrap();
        client.put_index(&index, &body).await.unwrap();
        client
            .bulk(
                &index,
                &[
                    BulkOperation::upsert("unnormalized", json!({"coordinates":[3.0,0.0]})),
                    BulkOperation::upsert("other", json!({"coordinates":[1.0,0.0]})),
                ],
                Refresh::WaitFor,
                false,
            )
            .await
            .unwrap();
        let query = match engine {
            Engine::Elasticsearch => {
                json!({"knn":{"field":"coordinates","query_vector":[1,0],"k":1,"num_candidates":2}})
            }
            Engine::OpenSearch => json!({"query":{"knn":{"coordinates":{"vector":[1,0],"k":1}}}}),
        };
        let response = client.search(&index, &query).await.unwrap();
        client.delete_index(&index).await.unwrap();
        assert_eq!(response.raw()["hits"]["hits"][0]["_id"], "unnormalized");
    }
}

#[test]
// PHP MappingsAddressedTest::an_array_of_query_strings_builds_each_query
// PHP MappingsAddressedTest::boolean_queries_accept_an_array
// PHP MappingsAddressedTest::test_boolean_query_string_clauses_accept_multiple_queries
// PHP MappingsAddressedTest::test_query_callback_flattens_results_in_input_order
// PHP MappingsAddressedTest::test_changes_to_properties_refresh_the_active_boost
// PHP MappingsAddressedTest::test_image_fields_exclude_other_text_fields
// PHP MappingsAddressedTest::test_cloned_properties_keep_their_field_configuration
// PHP MappingsAddressedTest::test_custom_field_metadata_keeps_numeric_names
// PHP MappingsAddressedTest::test_restored_plain_keyword_preserves_case
// PHP MappingsAddressedTest::test_text_presets_query_the_mapped_keyword_subfield
fn query_clauses_and_property_views_keep_order_and_current_configuration() {
    use sigmie::search::query::term;
    let callback = |_: &Field, _: &str, input: &str| vec![term("title", input), term("alias", input)];
    let mut props = Properties::new([
        Field::new("active", "boolean"),
        Field::new("body", "text").with_queries(callback),
        Field::new("title", "text").with_metadata(
            json!({"description":"Original title","0":"label"})
                .as_object()
                .unwrap()
                .clone(),
        ),
        Field::new("photo", "image"),
        Field::new("caption", "text"),
        Field::new("first", "boost"),
        Field::raw("sku", json!({"type":"keyword"})),
    ]);
    let preserved = props.clone();
    props.insert(
        Field::new("title", "text").with_metadata(json!({"description":"Updated title"}).as_object().unwrap().clone()),
    );
    let initial = preserved.resolve("title").unwrap().0.to_raw();
    assert_eq!(initial["meta"]["description"], "Original title");
    assert_eq!(initial["meta"]["0"], "label");
    assert_eq!(
        props.resolve("title").unwrap().0.to_raw()["meta"]["description"],
        "Updated title"
    );
    assert_eq!(props.fields_of_type("image")[0].0, "photo");
    assert_eq!(props.fields_of_type("image").len(), 1);
    assert!(props.resolve("sku").unwrap().0.to_raw().get("normalizer").is_none());
    props.insert(Field::new("second", "boost"));
    props.remove("first").unwrap();
    assert_eq!(props.boost_field().unwrap().0, "second");
    let mut search = Search::new(&props);
    search
        .scoped_query("one", 1., Some(vec!["body".into()]))
        .scoped_query("two", 1., Some(vec!["body".into()]))
        .scoped_query("ignored", 1., Some(vec!["active".into()]))
        .scoped_query(" ACTIVE ", 1., Some(vec!["active".into()]))
        .scoped_query("active", 1., Some(vec!["active".into()]))
        .scoped_query("hello", 1., Some(vec!["title".into()]))
        .scoped_query("world", 1., Some(vec!["title".into()]));
    let request = search.make_search().unwrap();
    let score = &request["query"]["function_score"];
    let inputs = score["query"]["bool"]["must"][1]["bool"]["should"].as_array().unwrap();
    assert_eq!(inputs.len(), 7);
    let active = json!({"term":{"active":{"boost":1,"value":true}}});
    assert_eq!(
        inputs
            .iter()
            .flat_map(field_clauses)
            .filter(|clause| **clause == active)
            .count(),
        2
    );
    for (input, value) in inputs[..2].iter().zip(["one", "two"]) {
        assert_eq!(
            &field_clauses(input)[1..],
            [
                json!({"term":{"title":{"boost":1,"value":value}}}),
                json!({"term":{"alias":{"boost":1,"value":value}}}),
            ]
        );
    }
    for (input, value) in inputs[5..].iter().zip(["hello", "world"]) {
        assert!(
            field_clauses(input)
                .iter()
                .any(|clause| clause["match"]["title"]["query"] == value)
        );
    }
    assert_eq!(score["script_score"]["script"]["params"], json!({"field":"second"}));
    props.remove("second").unwrap();
    assert!(props.boost_field().is_none());

    for kind in ["category", "email"] {
        let field = Field::new("field", kind);
        let mut raw = field.to_raw();
        raw["fields"] = json!({"exact":{"type":"keyword"}});
        let fields = Properties::new([Field::raw("field", raw)]);
        let mut search = Search::new(&fields);
        search.query("Example");
        let request = search.make_search().unwrap();
        let clauses = field_clauses(&request["query"]["bool"]["must"][1]["bool"]["should"][0]);
        assert!(clauses.contains(&json!({"term":{"field.exact":{"boost":1,"value":"Example"}}})));
    }
}

#[test]
// PHP MappingsAddressedTest::mapping_roundtrip_restores_searchable_facets
// PHP MappingsAddressedTest::test_date_facet_uses_the_first_format_in_iteration_order
// PHP MappingsAddressedTest::test_facet_mode_and_boost_eligibility
fn restored_fields_keep_facet_sources_formats_and_eligibility() {
    use sigmie::search::parse_facets;

    let props = Properties::new([
        Field::new("genre", "text").with_keyword().sortable().disjunctive(),
        Field::raw("day", json!({"type":"date","format":"yyyy-MM-dd||epoch_millis"})),
        Field::new("rank", "boost"),
    ]);
    let raw = props.to_raw();
    let restored = Properties::from_raw(&raw);
    let genre = restored.resolve("genre").unwrap().0;
    assert_eq!(genre.to_raw()["fields"], raw["genre"]["fields"]);
    assert_eq!(genre.sort_name("genre").as_deref(), Some("genre.sortable"));
    assert!(props.resolve("genre").unwrap().0.disjunctive);
    let facets = parse_facets(&restored, "genre day rank", "").unwrap();
    let aggs = facets.aggregations;
    assert_eq!(aggs["genre"]["aggs"]["genre"]["terms"]["field"], "genre.keyword");
    assert_eq!(
        aggs["day"]["aggs"]["day"]["stats"],
        json!({"field":"day","format":"yyyy-MM-dd"})
    );
    assert_eq!(facets.errors.len(), 1);
    assert_eq!(facets.errors[0]["field"], "rank");
}

#[test]
// PHP MappingsAddressedTest::test_html_highlight_crossing_an_opening_tag_stays_balanced
// PHP MappingsAddressedTest::test_html_highlight_spanning_a_line_break_preserves_the_tag
fn highlighting_reopens_around_element_boundaries() {
    let properties = Properties::new([Field::new("body", "html")]);
    let mut search = Search::new(&properties);
    search.highlighting(&["body"], "<em>", "</em>");
    let engine = json!({"hits":{"total":{"value":1},"hits":[{
        "_id":"1","_source":{"body":"green tea"},
        "highlight":{"body":["<em>green <b>tea</em></b>","<em>one<br>two</em>"]}
    }]}});
    let response = search.format_response(&engine, None, 200).unwrap();
    assert_eq!(
        response["hits"][0]["highlight"]["body"],
        json!(["<em>green </em><b><em>tea</em></b>", "<em>one</em><br><em>two</em>"])
    );
}

#[test]
fn mixed_html_and_plain_highlighting_escapes_plain_fields_and_prevents_tag_spoofing() {
    let properties = Properties::new([Field::new("title", "text"), Field::new("body", "html")]);
    let mut search = Search::new(&properties);
    search.highlighting(&["title", "body"], "<mark>", "</mark>");
    let request = search.make_search().unwrap();
    assert_eq!(request["highlight"]["encoder"], "default");
    assert_eq!(request["highlight"]["fields"]["body"]["pre_tags"], json!(["<mark>"]));
    assert_eq!(request["highlight"]["fields"]["body"]["post_tags"], json!(["</mark>"]));
    let pre = request["highlight"]["fields"]["title"]["pre_tags"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let post = request["highlight"]["fields"]["title"]["post_tags"][0]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(pre, "<mark>");
    assert_ne!(post, "</mark>");

    let engine = json!({"hits":{"total":{"value":1},"hits":[{
        "_id":"1",
        "_source":{"title":"<script>alert(1)</script> <mark>spoof</mark> tea","body":"<p>tea</p>"},
        "highlight":{
            "title":[format!("<script>alert(1)</script> <mark>spoof</mark> {pre}t&a{post}")],
            "body":["<mark>green <b>tea</mark></b>"]
        }
    }]}});
    let response = search.format_response(&engine, None, 200).unwrap();
    assert_eq!(
        response["hits"][0]["highlight"]["title"],
        json!(["&lt;script&gt;alert(1)&lt;/script&gt; &lt;mark&gt;spoof&lt;/mark&gt; <mark>t&amp;a</mark>"])
    );
    assert_eq!(
        response["hits"][0]["highlight"]["body"],
        json!(["<mark>green </mark><b><mark>tea</mark></b>"])
    );
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
// PHP MappingsTest::cosine_semantic_builder
// PHP MappingsTest::euclidean_semantic_builder
// PHP MappingsTest::dot_product_semantic_builder
// PHP MappingsTest::max_inner_product_semantic_builder
// PHP MappingsTest::quantized_index_type_semantic_builder
// PHP MappingsTest::semantic_builder_rejects_unknown_index_type
// PHP MappingsTest::dimensions_accuracy_1
// PHP MappingsTest::dimensions_accuracy_2
// PHP MappingsTest::dimensions_accuracy_3
// PHP MappingsTest::dimensions_accuracy_5
// PHP MappingsTest::script_score_strategy
async fn both_engines_store_the_semantic_builder_graph_and_similarity_options() {
    use sigmie::{
        engine::Client,
        semantic::{FieldKind, SemanticField, Similarity, VectorField, embedding_mapping},
    };
    let (elastic, index) = engine_index("vector-settings");
    let endpoint = std::env::var("SIGMIE_TEST_OPENSEARCH").expect("Set SIGMIE_TEST_OPENSEARCH");
    let open = Client::new(&endpoint, Engine::OpenSearch).unwrap();
    let mut fields: Vec<_> = [
        ("cos", Similarity::Cosine, "cosinesimil"),
        ("l2", Similarity::Euclidean, "l2"),
        ("dot", Similarity::DotProduct, "innerproduct"),
        ("max", Similarity::MaxInnerProduct, "innerproduct"),
    ]
    .into_iter()
    .map(|(field, similarity, _)| {
        let mut vector = VectorField::default();
        vector.similarity = Some(similarity);
        SemanticField::new(field, [vector])
    })
    .collect();
    for (name, level, dims) in [
        ("first", 1, 256),
        ("third", 3, 512),
        ("fifth", 5, 256),
        ("exact", 7, 256),
    ] {
        fields.push(SemanticField::new(name, [VectorField::accuracy(level, dims).unwrap()]));
    }
    let mut graph = VectorField::default();
    graph.index_type("bbq_hnsw").unwrap();
    let mut flat = VectorField::default();
    flat.index_type("int8_flat").unwrap();
    let quantized = SemanticField::new("quant", [graph, flat]);
    assert!(VectorField::default().index_type("bbq_disk").is_err());
    assert!(
        embedding_mapping(std::slice::from_ref(&quantized), Engine::OpenSearch)
            .unwrap_err()
            .to_string()
            .contains("bbq_hnsw")
    );

    for client in [&elastic, &open] {
        let engine = client.engine();
        let mut fields = fields.clone();
        if engine == Engine::Elasticsearch {
            fields.push(quantized.clone());
        }
        let properties = embedding_mapping(&fields, engine).unwrap();
        let props = Properties::from_raw(&json!({"_embeddings":properties}));
        let body = Analysis::default().try_index_body_for(&props, 1, 0, engine).unwrap();
        client.put_index(&index, &body).await.unwrap();
        let raw = client.get_index(&index).await.unwrap().unwrap();
        client.delete_index(&index).await.unwrap();
        let mappings = Mappings::from_raw(&raw[&index]).unwrap();
        for (name, expected_metric, dims, m, ef) in [
            ("cos", "cosine", 256, 64, 300),
            ("l2", "l2_norm", 256, 64, 300),
            ("dot", "dot_product", 256, 64, 300),
            ("max", "max_inner_product", 256, 64, 300),
            ("first", "cosine", 256, 12, 60),
            ("third", "cosine", 512, 34, 212),
            ("fifth", "cosine", 256, 40, 300),
        ] {
            let field = fields.iter().find(|field| field.path == name).unwrap();
            let vector = field.vectors[0].name(&FieldKind::Text);
            let path = format!("_embeddings.{name}.{vector}");
            let stored = &mappings.properties.resolve(&path).unwrap().0.mapping_options();
            let (options, actual_dims, metric) = match engine {
                Engine::Elasticsearch => (&stored["index_options"], &stored["dims"], expected_metric),
                Engine::OpenSearch => (
                    &stored["method"]["parameters"],
                    &stored["dimension"],
                    match expected_metric {
                        "l2_norm" => "l2",
                        "cosine" => "cosinesimil",
                        _ => "innerproduct",
                    },
                ),
            };
            assert_eq!(actual_dims, dims);
            assert_eq!(options["m"], m);
            assert_eq!(options["ef_construction"], ef);
            let actual_metric = if engine == Engine::Elasticsearch {
                &stored["similarity"]
            } else {
                &stored["method"]["space_type"]
            };
            assert_eq!(actual_metric, metric);
        }
        let path = "_embeddings.exact.exact_dims256_cosine_script.vector";
        let exact = &mappings.properties.resolve(path).unwrap().0.mapping_options();
        if engine == Engine::Elasticsearch {
            assert_eq!(exact["dims"], 256);
            assert_eq!(exact["index"], false);
            assert!(exact.get("index_options").is_none());
            let graph = &mappings
                .properties
                .resolve("_embeddings.quant.bbq_hnsw_m64_efc300_dims256_cosine_concat")
                .unwrap()
                .0
                .mapping_options();
            assert_eq!(graph["index_options"]["type"], "bbq_hnsw");
            assert_eq!(graph["index_options"]["m"], 64);
            assert_eq!(graph["index_options"]["ef_construction"], 300);
            let flat = &mappings
                .properties
                .resolve("_embeddings.quant.int8_flat_dims256_cosine_concat")
                .unwrap()
                .0
                .mapping_options();
            assert_eq!(flat["index_options"]["type"], "int8_flat");
            assert!(flat["index_options"].get("m").is_none());
        } else {
            assert_eq!(exact["dimension"], 256);
            assert!(exact.get("method").is_none());
        }
    }
}

#[test]
// PHP MappingsAddressedTest::an_image_field_keeps_cosine_similarity
// PHP MappingsAddressedTest::nested_vector_to_raw_returns_an_array
// PHP MappingsAddressedTest::test_exact_query_serializes_components_as_a_vector
// PHP MappingsAddressedTest::test_exact_vector_scores_only_nested_children_with_a_vector
// PHP MappingsAddressedTest::test_image_callback_selects_image_similarity
// PHP MappingsAddressedTest::test_opensearch_knn_caps_the_requested_window
// PHP MappingsAddressedTest::test_opensearch_scores_unnormalized_nested_dot_products_as_inner_products
// PHP MappingsAddressedTest::test_rebuilding_vectors_recomputes_inferred_similarity
// PHP MappingsAddressedTest::test_unnormalized_indexed_dot_product_accepts_non_unit_vectors
// PHP MappingsAddressedTest::test_unnormalized_opensearch_dot_product_uses_positive_inner_product_scores
fn native_semantic_requests_keep_vector_guards_and_scoring() {
    use sigmie::semantic::{
        FieldKind, SemanticField, SemanticInput, SemanticQuery, SemanticSearch, Similarity, VectorField,
    };
    use std::collections::HashMap;

    let mut image = VectorField::accuracy(3, 256).unwrap();
    assert_eq!(image.effective_similarity(&FieldKind::Image), Similarity::Euclidean);
    image.boosted_by = Some("weight".into());
    assert_eq!(image.effective_similarity(&FieldKind::Image), Similarity::DotProduct);
    image.similarity = Some(Similarity::Cosine);
    assert_eq!(image.effective_similarity(&FieldKind::Image), Similarity::Cosine);
    let mut dot = VectorField::accuracy(1, 2).unwrap();
    dot.similarity = Some(Similarity::DotProduct);
    dot.normalize = false;
    assert_eq!(
        dot.mapping(&FieldKind::Text, Engine::Elasticsearch).unwrap()["similarity"],
        "max_inner_product"
    );
    let dot = SemanticField::new("v", [dot]);
    let input = SemanticQuery::new(SemanticInput::Vector(vec![1.0, 0.0]));
    let mut exact = VectorField::accuracy(7, 2).unwrap();
    exact.similarity = Some(Similarity::DotProduct);
    exact.normalize = false;
    let field = SemanticField::new("chunks", [exact.clone()]);
    for engine in [Engine::Elasticsearch, Engine::OpenSearch] {
        let search = SemanticSearch {
            engine,
            ..Default::default()
        };
        let result = search
            .clauses(
                std::slice::from_ref(&field),
                std::slice::from_ref(&input),
                &HashMap::new(),
            )
            .unwrap();
        let clause = &result.query[0]["nested"];
        let score = &clause["query"]["function_score"];
        assert_eq!(clause["path"], "_embeddings.chunks.exact_dims2_dot_product_script");
        assert_eq!(
            score["query"]["exists"]["field"],
            "_embeddings.chunks.exact_dims2_dot_product_script.vector"
        );
        assert_eq!(
            score["script_score"]["script"]["params"]["query_vector"],
            json!([1.0, 0.0])
        );
        if engine == Engine::OpenSearch {
            exact.similarity = Some(Similarity::MaxInnerProduct);
            let inner = SemanticField::new("chunks", [exact.clone()]);
            let result = search
                .clauses(&[inner], std::slice::from_ref(&input), &HashMap::new())
                .unwrap();
            let script = &score["script_score"]["script"]["source"];
            assert_eq!(
                result.query[0]["nested"]["query"]["function_score"]["script_score"]["script"]["source"],
                *script
            );
            assert!(
                script
                    .as_str()
                    .unwrap()
                    .contains("product < 0 ? 1 / (1 - product) : product + 1")
            );
        }
    }
    for (window, k) in [(20, 20), (10001, 10000)] {
        let search = SemanticSearch {
            engine: Engine::OpenSearch,
            candidate_window: window,
            ..Default::default()
        };
        let query = search
            .clauses(
                std::slice::from_ref(&dot),
                std::slice::from_ref(&input),
                &HashMap::new(),
            )
            .unwrap();
        let path = format!("_embeddings.v.{}", dot.vectors[0].name(&FieldKind::Text));
        assert_eq!(query.query[0]["knn"][path]["k"], k);
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP MappingsTest::all_fields
// PHP MappingsTest::analyzers_collection
// PHP MappingsTest::helper_fields_search_elasticsearch_hits
// PHP MappingsTest::html_custom_analyzer
// PHP MappingsTest::nested
// PHP MappingsTest::nested_field_names_from_index
// PHP MappingsTest::object
// PHP MappingsTest::object_field_names_from_index
// PHP MappingsTest::recursive_mapping_helpers_from_index_match_elasticsearch_search_results
// PHP MappingsTest::test_search_as_you_type_uses_shingles_with_a_custom_analyzer
async fn live_schema_helpers_keep_names_scopes_and_custom_analysis() {
    use sigmie::engine::{Document, Refresh};
    let (client, index) = engine_index("properties");
    let mut analyzer = Analysis::from_raw(json!({})).unwrap();
    analyzer
        .pipeline("lower_words")
        .token_filter("case", json!({"type":"lowercase"}))
        .unwrap();
    let props = Properties::new([
        Field::new("title", "text"),
        Field::container(
            "comments",
            "nested",
            Properties::new([
                Field::new("comment_id", "keyword"),
                Field::new("text", "text"),
                Field::container(
                    "user",
                    "nested",
                    Properties::new([Field::new("name", "keyword"), Field::new("age", "integer")]),
                ),
            ]),
        ),
        Field::container(
            "contact",
            "object",
            Properties::new([Field::new("name", "name"), Field::new("email", "email")]),
        ),
        Field::new("headline", "search_as_you_type").with_analyzer("lower_words", analyzer),
        Field::new("stock", "long"),
        Field::new("rating", "double"),
        Field::new("score", "scaled_float"),
        Field::new("sku", "keyword"),
        Field::new("html", "html"),
    ]);
    assert_eq!(
        props.field_names(false),
        [
            "title",
            "comments.comment_id",
            "comments.text",
            "comments.user.name",
            "comments.user.age",
            "contact.name",
            "contact.email",
            "headline",
            "stock",
            "rating",
            "score",
            "sku",
            "html"
        ]
    );
    assert_eq!(
        props.field_names(true),
        [
            "title",
            "comments",
            "comments.comment_id",
            "comments.text",
            "comments.user",
            "comments.user.name",
            "comments.user.age",
            "contact",
            "contact.name",
            "contact.email",
            "headline",
            "stock",
            "rating",
            "score",
            "sku",
            "html"
        ]
    );
    let body = Analysis::default().index_body(&props, 1, 0);
    client.put_index(&index, &body).await.unwrap();
    let collection = client
        .collection(&index)
        .with_properties(props)
        .with_refresh(Refresh::WaitFor);
    collection.merge(&[
        Document::new(json!({"title":"Runtime mappings","headline":"Quick brown fox","stock":12,
            "rating":4.8,"score":9.5,"sku":"A-1","comments":[{"comment_id":"one","text":"recursive mappings","user":[{"name":"Nico","age":30}]}],
            "author":{"name":"Jane Smith"},"phones":[{"country":"GR"}]})).with_id("alpha"),
        Document::new(json!({"title":"Irrelevant document","headline":"Slow red fox","stock":3,
            "rating":3.5,"score":4.5,"sku":"B-2","comments":[{"comment_id":"two","text":"none"}]})).with_id("beta"),
    ]).await.unwrap();
    let raw = client.get_index(&index).await.unwrap().unwrap();
    let restored = Mappings::from_raw(&raw[&index]).unwrap();
    let props = &restored.properties;
    let mut search = Search::new(props);
    search.fields = Some(vec!["headline".into()]);
    search.filters = "sku:'A-1' AND score>'9'".into();
    let exact = search.execute(&client, &index).await.unwrap();
    let mut search = Search::new(props);
    search.fields = Some(vec!["headline".into()]);
    search.query("QUICK BRO");
    let prefix = search.execute(&client, &index).await.unwrap();
    let mut search = Search::new(props);
    search.query("Runtime");
    let recursive = search.execute(&client, &index).await.unwrap();
    client.delete_index(&index).await.unwrap();
    for response in [exact, prefix, recursive] {
        assert_eq!(response["total"], 1);
        assert_eq!(response["hits"][0]["_id"], "alpha");
    }
    assert_eq!(props.resolve("contact").unwrap().0.ty(), "object");
    assert_eq!(props.resolve("contact.name").unwrap().0.kind(), "name");
    assert_eq!(props.resolve("contact.email").unwrap().0.kind(), "email");
    assert_eq!(props.resolve("comments.user").unwrap().0.ty(), "nested");
    assert_eq!(props.resolve("comments.user.name").unwrap().1, Some("comments.user"));
    assert_eq!(props.resolve("author").unwrap().0.ty(), "object");
    assert_eq!(props.resolve("phones").unwrap().0.ty(), "object");
    assert!(props.resolve("title.raw").is_none());
    assert!(props.field_names(false).contains(&"comments.comment_id".to_owned()));
    assert_eq!(
        props.resolve("html").unwrap().0.to_raw()["analyzer"],
        "html_field_analyzer"
    );
    assert!(restored.analysis.component(Component::Analyzer, "default").is_some());
    assert_eq!(
        restored.analysis.component(Component::Analyzer, "lower_words").unwrap()["filter"],
        json!(["case"])
    );
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP MappingsTest::test_date_range_with_epoch_fallback_accepts_php_dates
// PHP MappingsTest::validate_date
// PHP MappingsTest::validate_datetime
// PHP MappingsTest::date_format
// PHP MappingsTest::double_field_mapping
async fn live_date_and_numeric_formats_survive_writes() {
    use chrono::DateTime;
    use sigmie::engine::{Document, Refresh};

    let (client, index) = engine_index("date");
    let props = Properties::new([
        Field::new("published", "date"),
        Field::new("created", "date_time"),
        Field::new("precise", "double"),
        Field::raw("native", json!({"type":"date"})),
        Field::raw(
            "available",
            json!({"type":"date_range","format":"dd/MM/uuuu||epoch_millis"}),
        ),
    ]);
    let date = props.resolve("published").unwrap().0;
    let time = props.resolve("created").unwrap().0;
    for invalid in [json!(1), json!(true), json!("foo"), json!([{"lat":12.34,"lon":56.78}])] {
        assert!(date.validate(&invalid).is_err());
        assert!(time.validate(&invalid).is_err());
    }
    assert!(date.validate(&json!("2023-04-07")).is_ok());
    assert!(time.validate(&json!("2023-04-07")).is_err());
    for text in [
        "2023-04-07T12:38:29",
        "2023-04-07T12:38:29.000000Z",
        "2023-04-07T12:38:29.000+02:00",
    ] {
        assert!(date.validate(&json!(text)).is_err());
        assert!(time.validate(&json!(text)).is_ok());
    }
    let bound = DateTime::parse_from_rfc3339("2024-06-15T12:45:00Z").unwrap();
    let value = props.resolve("available").unwrap().0.date_for_write(&bound).unwrap();
    assert_eq!(value, "15/06/2024");
    let body = Analysis::default().index_body(&props, 1, 0);
    client.put_index(&index, &body).await.unwrap();
    let collection = client
        .collection(&index)
        .with_properties(props)
        .with_refresh(Refresh::WaitFor);
    collection
        .merge(&[
            Document::new(json!({"published":"2023-04-07","created":"2023-04-07T12:38:29.000000Z",
            "native":"2023-04-07T12:38:29.000000Z","available":{"gte":value,"lt":"01/07/2024"},
            "precise":1e39}))
            .with_id("first"),
            Document::new(
                json!({"published":"2023-04-08","created":"2023-04-08T12:38:29.000000+02:00",
            "native":"2023-04-08T12:38:29.000000+02:00"}),
            )
            .with_id("second"),
        ])
        .await
        .unwrap();
    let total = client.count(&index, None).await.unwrap();
    let range = client
        .count(
            &index,
            Some(&json!({"range":{"available":{"gte":"16/06/2024","lte":"16/06/2024"}}})),
        )
        .await
        .unwrap();
    let raw = client.get_index(&index).await.unwrap().unwrap();
    client.delete_index(&index).await.unwrap();
    assert_eq!(total, 2);
    assert_eq!(range, 1);
    let restored = Mappings::from_raw(&raw[&index]).unwrap();
    assert_eq!(restored.properties.resolve("precise").unwrap().0.ty(), "double");
}

#[tokio::test]
// PHP MappingsAddressedTest::test_an_incomplete_batch_does_not_store_a_partial_average
// PHP MappingsAddressedTest::test_boost_scales_the_normalized_embedding
// PHP MappingsAddressedTest::test_keyed_documents_keep_their_embeddings_across_batches
// PHP MappingsAddressedTest::test_literal_dotted_key_reuses_stored_embedding
async fn document_embedding_batches_preserve_identity_and_reuse_stored_vectors() {
    use serde_json::Value;
    use sigmie::semantic::{
        EmbedInput, EmbeddingMode, EmbeddingProvider, FieldKind, ProviderFuture, SemanticField, VectorField,
        embed_documents,
    };
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct Provider {
        calls: AtomicUsize,
        size: usize,
        incomplete: bool,
    }
    impl EmbeddingProvider for Provider {
        fn max_batch_size(&self) -> usize {
            self.size
        }
        fn embed_batch<'a>(&'a self, texts: &'a [EmbedInput], _: EmbeddingMode) -> ProviderFuture<'a, Vec<Vec<f64>>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::Relaxed);
                let mut vectors = vec![];
                for input in texts {
                    vectors.push(match input.text().unwrap() {
                        "alpha" => vec![1.0, 0.0],
                        "beta" => vec![0.0, 1.0],
                        _ => vec![0.0, 3.0],
                    });
                }
                if self.incomplete {
                    vectors.pop();
                }
                Ok(vectors)
            })
        }
    }

    let adapter = Provider {
        calls: AtomicUsize::new(0),
        size: 1,
        incomplete: false,
    };
    let providers = HashMap::from([("default".to_owned(), &adapter as &dyn EmbeddingProvider)]);
    let vector = VectorField::accuracy(2, 2).unwrap();
    let name = vector.name(&FieldKind::Text);
    let tags = SemanticField::new("tags", [vector.clone()]);
    let documents = [
        json!({"id":"first","tags":"alpha"}),
        json!({"id":"second","tags":"beta"}),
    ];
    let embedded = embed_documents(&documents, std::slice::from_ref(&tags), &providers, None)
        .await
        .unwrap();
    assert_eq!(adapter.calls.load(Ordering::Relaxed), 2);
    for (index, id, vector) in [(0, "first", json!([1.0, 0.0])), (1, "second", json!([0.0, 1.0]))] {
        assert_eq!(embedded[index]["id"], id);
        assert_eq!(embedded[index]["_embeddings"]["tags"][&name], vector);
    }

    let mut boosted = vector.clone();
    boosted.boosted_by = Some("weight".into());
    let boosted_name = boosted.name(&FieldKind::Text);
    let field = SemanticField::new("title", [boosted]);
    let stored = embed_documents(&[json!({"title":"book","weight":2})], &[field], &providers, None)
        .await
        .unwrap();
    assert_eq!(stored[0]["_embeddings"]["title"][&boosted_name], json!([0.0, 2.0]));

    let field = SemanticField::new("details.title", [vector]);
    let original = json!({"details.title":"ignored","_embeddings":{"details.title":{(&name):[1.0,0.0]}}});
    let stored = embed_documents(&[original], &[field], &providers, None).await.unwrap();
    assert_eq!(adapter.calls.load(Ordering::Relaxed), 3);
    assert_eq!(stored[0]["_embeddings"]["details"]["title"][&name], json!([1.0, 0.0]));
    assert_eq!(stored[0]["_embeddings"]["details.title"], Value::Null);

    let incomplete = Provider {
        calls: AtomicUsize::new(0),
        size: 10,
        incomplete: true,
    };
    let providers = HashMap::from([("default".to_owned(), &incomplete as &dyn EmbeddingProvider)]);
    let doc = json!({"tags":["alpha","beta"]});
    let result = embed_documents(std::slice::from_ref(&doc), &[tags], &providers, None).await;
    assert!(result.is_err());
    assert_eq!(incomplete.calls.load(Ordering::Relaxed), 1);
    assert!(doc.get("_embeddings").is_none());
}

#[test]
// PHP MappingsAddressedTest::built_properties_keep_their_nested_fields_subfields_and_vector_settings
// PHP MappingsAddressedTest::test_failed_child_configuration_keeps_the_existing_schema
// PHP MappingsAddressedTest::test_price_copies_its_value_to_the_requested_field
// PHP MappingsAddressedTest::test_restored_scalar_fields_keep_native_options
fn schema_snapshots_own_their_child_and_analysis_configuration() {
    fn schema(version: u32) -> Mappings {
        let mut index_analysis = Analysis::from_raw(json!({})).unwrap();
        index_analysis.analyzer("title_words", "standard", &[], &[]);
        if version == 2 {
            index_analysis
                .pipeline("title_words")
                .token_filter("trim", json!({"type":"trim"}))
                .unwrap();
        }
        let mut title = Field::new("title", "text").with_analyzer("title_words", index_analysis);
        let mut reviews = Field::container("reviews", "nested", Properties::new([Field::new("comment", "text")]));
        let result = reviews.configure_children(|children| {
            children.remove("comment");
            children.insert(Field::new("unpublished", "text"));
            Err("Schema source unavailable".into())
        });
        assert_eq!(result.unwrap_err(), "Schema source unavailable");
        if version == 2 {
            title = title.sortable();
            reviews
                .configure_children(|children| {
                    children.insert(
                        Field::new("comment", "text")
                            .with_metadata(json!({"description":"Review text"}).as_object().unwrap().clone()),
                    );
                    Ok(())
                })
                .unwrap();
        }
        let props = Properties::new([
            title,
            reviews,
            Field::raw("quantity", json!({"type":"integer","coerce":false})),
            Field::raw("active", json!({"type":"boolean","null_value":false})),
            Field::raw("location", json!({"type":"geo_point","ignore_z_value":false})),
            Field::new("price", "price")
                .with_scaling_factor(10.)
                .with_copy_target("all_prices"),
        ]);
        let mut body = Analysis::default().index_body(&props, 1, 0);
        let dimensions = if version == 1 { 128 } else { 256 };
        body["mappings"]["_meta"]["_sigmie_fields"] = json!({"version":1,"fields":[
            {"path":"title","vectors":[{"accuracy":1,"dimensions":dimensions,"api":"encoder"}]}
        ]});
        Mappings::from_raw(&body).unwrap()
    }
    let first = schema(1);
    let second = schema(2);
    let mut edited = Mappings::from_raw(&first.to_raw(Engine::Elasticsearch)).unwrap();
    let mut reviews = edited.properties.remove("reviews").unwrap();
    reviews
        .configure_children(|children| {
            children.remove("comment").unwrap();
            Ok(())
        })
        .unwrap();
    edited.properties.insert(reviews);

    assert!(edited.properties.resolve("reviews.comment").is_none());
    for engine in [Engine::Elasticsearch, Engine::OpenSearch] {
        let exported = edited.to_raw(engine);
        assert_eq!(exported["properties"]["reviews"]["properties"], json!({}));
        let restored = Mappings::from_raw(&exported).unwrap();
        assert!(restored.properties.resolve("reviews.comment").is_none());
    }

    for (index, dimensions, filter, sortable) in
        [(&first, 128, json!([]), false), (&second, 256, json!(["trim"]), true)]
    {
        assert_eq!(
            index.analysis.component(Component::Analyzer, "title_words").unwrap()["filter"],
            filter
        );
        assert_eq!(index.semantic_fields().unwrap()[0].vectors[0].dimensions, dimensions);
        assert_eq!(
            index
                .properties
                .resolve("title")
                .unwrap()
                .0
                .sort_name("title")
                .is_some(),
            sortable
        );
        assert_eq!(index.properties.resolve("reviews.comment").unwrap().1, Some("reviews"));
        assert!(index.properties.resolve("reviews.unpublished").is_none());
    }
    assert!(first.properties.resolve("reviews.comment").unwrap().0.mapping_options()["meta"]["description"].is_null());
    assert_eq!(
        second
            .properties
            .resolve("reviews.comment")
            .unwrap()
            .0
            .mapping_options()["meta"]["description"],
        "Review text"
    );
    let raw = second.to_raw(Engine::Elasticsearch);
    assert_eq!(raw["properties"]["price"]["copy_to"], "all_prices");
    assert_eq!(raw["properties"]["price"]["scaling_factor"], 10.);
    assert_eq!(raw["properties"]["quantity"]["coerce"], false);
    assert_eq!(raw["properties"]["active"]["null_value"], false);
    assert_eq!(raw["properties"]["location"]["ignore_z_value"], false);
}

#[test]
// PHP MappingsAddressedTest::test_unicode_boolean_field_name_matches_ignoring_case
fn boolean_queries_use_unicode_full_case_folding() {
    let properties = Properties::new([
        Field::new("Straße", "boolean"),
        Field::new("ενεργό", "boolean"),
        Field::new("ı", "boolean"),
    ]);
    let mut search = Search::new(&properties);
    search.query("\0 STRASSE\u{2003}").query("ΕΝΕΡΓΌ").query("I");
    let request = search.make_search().unwrap();
    let inputs = request["query"]["bool"]["must"][1]["bool"]["should"]
        .as_array()
        .unwrap();
    let clauses = || inputs.iter().flat_map(field_clauses);
    for field in ["Straße", "ενεργό"] {
        assert!(
            clauses().any(|clause| clause["term"][field] == json!({"boost":1,"value":true})),
            "{request}"
        );
    }
    assert!(!clauses().any(|clause| clause["term"].get("ı").is_some()), "{request}");

    let mut blank = Search::new(&properties);
    blank.query("\0\u{2003}");
    let request = blank.make_search().unwrap();
    assert_eq!(
        request["query"]["bool"]["must"][1]["bool"]["should"],
        json!([{"match_all":{"boost":1}}])
    );
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP MappingsTest::email_with_callback
// PHP MappingsTest::email_with_callback_queries
// PHP MappingsTest::normalizer_creation_and_failure_paths_are_backed_by_elasticsearch_hits
// PHP MappingsTest::testing_index_assertions_use_elasticsearch_payload
async fn live_custom_analysis_and_query_callbacks_keep_their_overrides() {
    use sigmie::{
        engine::{Document, Refresh},
        search::{analysis::mapping_filter, query},
    };
    let (client, index) = engine_index("custom");
    let mut analysis = Analysis::from_raw(json!({})).unwrap();
    let mut pipeline = analysis.pipeline("email_search");
    pipeline.tokenizer("address_parts", json!({"type":"pattern","pattern":r"(@|\.)"}));
    pipeline
        .token_filter("address_case", json!({"type":"lowercase"}))
        .unwrap();
    let email = Field::raw(
        "email",
        json!({"type":"text","index_prefixes":{"min_chars":1,"max_chars":10}}),
    )
    .with_keyword()
    .with_analyzer("email_search", analysis);
    let custom = email.clone().with_queries(|_, path, value| {
        vec![
            query::match_query(path, value, None, None, None),
            query::prefix(path, value),
            query::term(&format!("{path}.keyword"), value),
        ]
    });
    let props = Properties::new([email, Field::new("title", "text")]);
    let custom_props = Properties::new([custom]);
    let mut analysis = Analysis::default();
    analysis
        .pipeline("default")
        .token_filter("case", json!({"type":"lowercase"}))
        .unwrap();
    let body = analysis.index_body(&props, 1, 0);
    client.put_index(&index, &body).await.unwrap();
    let collection = client
        .collection(&index)
        .with_properties(props.clone())
        .with_refresh(Refresh::WaitFor);
    let docs = ["john.doe@gmail.com", "marc@hotmail.com", "phill.braun@outlook.com"]
        .into_iter()
        .enumerate()
        .map(|(i, email)| {
            Document::new(json!({"email":email,"title": if i==0 {"Testing assertions"} else {"Other"}}))
                .with_id(i.to_string())
        })
        .collect::<Vec<_>>();
    collection.merge(&docs).await.unwrap();
    let mut results = vec![];
    for (fields, query) in [
        (&props, "doe"),
        (&props, "com"),
        (&props, "bra"),
        (&custom_props, "doe"),
        (&custom_props, "com"),
        (&custom_props, "bra"),
    ] {
        let mut search = Search::new(fields);
        search.fields = Some(vec!["email".into()]);
        search.query(query);
        results.push(search.execute(&client, &index).await.unwrap());
    }
    let raw = client.get_index(&index).await.unwrap().unwrap();
    let restored = Mappings::from_raw(&raw[&index]).unwrap();
    let mut search = Search::new(&restored.properties);
    search.fields = Some(vec!["title".into()]);
    search.query("Testing");
    let hit = search.execute(&client, &index).await.unwrap();
    client.delete_index(&index).await.unwrap();
    assert_eq!(hit["hits"][0]["_id"], "0");
    assert_eq!(
        results
            .iter()
            .map(|result| result["total"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 3, 0, 1, 3, 1]
    );
    assert_eq!(results[0]["hits"][0]["_source"]["email"], "john.doe@gmail.com");
    assert_eq!(results[5]["hits"][0]["_source"]["email"], "phill.braun@outlook.com");
    assert!(raw[&index]["settings"]["index"].get("default_pipeline").is_none());
    assert!(restored.properties.resolve("title").is_some());
    for (section, id) in [
        (Component::Analyzer, "missing_analyzer"),
        (Component::Tokenizer, "missing_tokenizer"),
        (Component::TokenFilter, "missing_filter"),
        (Component::CharFilter, "missing_char_filter"),
    ] {
        assert!(restored.analysis.component(section, id).is_none());
    }

    let mut normalizers=Analysis::from_raw(json!({
        "normalizer":{
            "folded_keyword":{"type":"custom","char_filter":["dash_to_space","plus_to_space"],"filter":["lowercase","uppercase"]},
            "referenced_keyword":{"type":"custom","filter":["missing_filter"]}
        },
        "char_filter":{"dash_to_space":mapping_filter(&[("-", " ")]),"plus_to_space":mapping_filter(&[("+"," ")])}
    })).unwrap();
    assert!(normalizers.remove_stage(
        Component::Normalizer,
        "folded_keyword",
        Component::TokenFilter,
        "uppercase"
    ));
    assert!(normalizers.remove_stage(
        Component::Normalizer,
        "folded_keyword",
        Component::CharFilter,
        "plus_to_space"
    ));
    assert_eq!(
        normalizers.component(Component::Normalizer, "folded_keyword").unwrap(),
        &json!({"type":"custom","char_filter":["dash_to_space"],"filter":["lowercase"]})
    );
    assert_eq!(
        normalizers
            .component(Component::Normalizer, "referenced_keyword")
            .unwrap()["filter"],
        json!(["missing_filter"])
    );
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH and SIGMIE_TEST_OPENSEARCH"]
// PHP MappingsTest::opensearch_vector_driver_paths_match_elasticsearch_vector_hits
// PHP MappingsTest::opensearch_nested_vector_paths_match_elasticsearch_nested_hits
// PHP MappingsTest::opensearch_knn_mappings_restore_to_dense_vectors_after_elasticsearch_hit
// PHP MappingsTest::vector_field_searches_elasticsearch_hits
// PHP MappingsTest::embeddings_provider_field_searches_elasticsearch_hits
async fn native_vector_and_nested_mappings_keep_their_engine_query_paths() {
    use sigmie::{
        engine::{Client, Document, Refresh},
        search::query,
        semantic::{SemanticField, SemanticInput, SemanticQuery, SemanticSearch, Similarity, VectorField},
    };
    use std::collections::HashMap;
    let (elastic, index) = engine_index("driver");
    let endpoint = std::env::var("SIGMIE_TEST_OPENSEARCH").expect("Set SIGMIE_TEST_OPENSEARCH");
    let open = Client::new(&endpoint, Engine::OpenSearch).unwrap();
    let explicit = Field::raw(
        "embedding",
        json!({"type":"dense_vector","dims":3,"index":true,
        "similarity":"dot_product","index_options":{"type":"hnsw","m":16,"ef_construction":32}}),
    );

    for client in [&elastic, &open] {
        let engine = client.engine();
        let properties = Properties::new([
            Field::new("sku", "keyword"),
            Field::new("id", "identifier"),
            Field::vector("direct", 3),
            Field::container("metadata", "object", Properties::new([explicit.clone()])),
            Field::container("comments", "nested", Properties::new([Field::new("body", "text")])),
        ]);
        let body = Analysis::default()
            .try_index_body_for(&properties, 1, 0, engine)
            .unwrap();
        client.put_index(&index, &body).await.unwrap();
        client
            .collection(&index)
            .with_properties(properties.clone())
            .with_refresh(Refresh::WaitFor)
            .merge(&[
                Document::new(
                    json!({"sku":"A-1","id":7,"direct":[1,0,0],"metadata":{"embedding":[1,0,0]},
                "comments":[{"body":"matching nested vector context"}]}),
                )
                .with_id("alpha"),
                Document::new(
                    json!({"sku":"B-2","id":8,"direct":[0,1,0],"metadata":{"embedding":[0,1,0]},
                "comments":[{"body":"unrelated document"}]}),
                )
                .with_id("beta"),
            ])
            .await
            .unwrap();
        let mut hits = vec![];
        for (field, filter) in [
            ("direct", serde_json::Value::Null),
            (
                "metadata.embedding",
                json!({"bool":{"filter":[{"term":{"sku":"A-1"}}]}}),
            ),
        ] {
            let knn = query::knn(engine, field, json!([1.0, 0.0, 0.0]), 1, 10, &filter, 1.);
            let request = if engine == Engine::Elasticsearch {
                knn
            } else {
                json!({"query":knn})
            };
            hits.push(client.search(&index, &request).await.unwrap());
        }
        let nested = client
            .search(
                &index,
                &json!({"query":{"nested":{"path":"comments","query":{"match":{"comments.body":"matching"}}}}}),
            )
            .await
            .unwrap();
        let raw = client.get_index(&index).await.unwrap().unwrap();
        let restored = Mappings::from_raw(&raw[&index]).unwrap();
        for (stage, schema) in [("fresh", &properties), ("restored", &restored.properties)] {
            let mut search = Search::new(schema);
            search.filters = "id.sortable:7".into();
            let result = search.execute(client, &index).await.unwrap();
            assert_eq!(result["total"], 1, "{engine:?} {stage}");
            assert_eq!(result["hits"][0]["_id"], "alpha", "{engine:?} {stage}");
        }
        client.delete_index(&index).await.unwrap();
        for response in hits.into_iter().chain(std::iter::once(nested)) {
            assert_eq!(response.raw()["hits"]["hits"][0]["_id"], "alpha");
        }
        let stored = restored.properties.resolve("metadata.embedding").unwrap().0;
        assert_eq!(stored.vector_similarity(), Some(Similarity::DotProduct));
        if engine == Engine::OpenSearch {
            assert_eq!(stored.mapping_options()["dimension"], 3);
            assert_eq!(stored.mapping_options()["method"]["parameters"]["m"], 16);
            assert_eq!(stored.mapping_options()["method"]["parameters"]["ef_construction"], 32);
        }
    }
    for (metric, expected) in [
        ("cosinesimil", Similarity::Cosine),
        ("l2", Similarity::Euclidean),
        ("innerproduct", Similarity::DotProduct),
        ("unknown", Similarity::Cosine),
    ] {
        let props = Properties::from_raw(&json!({"embedding":{"type":"knn_vector","dimension":7,
            "method":{"name":"hnsw","space_type":metric,"parameters":{"m":16,"ef_construction":128}}}}));
        assert_eq!(
            props.resolve("embedding").unwrap().0.vector_similarity(),
            Some(expected)
        );
        let raw = props.to_raw_for(Engine::Elasticsearch);
        assert_eq!(raw["embedding"]["dims"], 7);
        assert_eq!(
            raw["embedding"]["index_options"],
            json!({"type":"hnsw","m":16,"ef_construction":128})
        );
        assert_eq!(raw["embedding"]["index"], true);
    }
    let mut exact = VectorField::accuracy(7, 4).unwrap();
    exact.similarity = Some(Similarity::Euclidean);
    let field = SemanticField::new("comments.vector", [exact]);
    let plan = SemanticSearch {
        engine: Engine::OpenSearch,
        ..Default::default()
    }
    .clauses(
        &[field],
        &[SemanticQuery::new(SemanticInput::Vector(vec![0.1, 0.2, 0.3, 0.4]))],
        &HashMap::new(),
    )
    .unwrap();
    let nested = &plan.query[0]["nested"];
    assert_eq!(nested["path"], "_embeddings.comments.vector.exact_dims4_l2_norm_script");
    let params = &nested["query"]["function_score"]["script_score"]["script"]["params"];
    assert_eq!(
        params["field"],
        "_embeddings.comments.vector.exact_dims4_l2_norm_script.vector"
    );
    assert_eq!(params["query_vector"], json!([0.1, 0.2, 0.3, 0.4]));
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP MappingsTest::mapping_type_helper_paths_are_backed_by_elasticsearch_hits
// PHP MappingsTest::properties_helpers_match_live_elasticsearch_mapping_and_search_results
async fn live_schema_views_preserve_user_fields_and_type_helpers() {
    use sigmie::{
        engine::{Document, Refresh},
        search::parse_facets,
        semantic::{FieldKind, SemanticField, VectorField, embedding_mapping},
    };
    let (client, index) = engine_index("schema-views");
    let props = Properties::new([
        Field::new("title", "text"),
        Field::new("photo", "image"),
        Field::new("suggest", "completion"),
        Field::new("boost", "boost"),
        Field::container("comments", "nested", Properties::new([Field::new("body", "text")])),
        Field::new("metadata", "flat_object"),
        Field::new("published", "boolean"),
        Field::new("category", "category"),
        Field::combo("searchable", ["title", "body"]),
        Field::container("items", "nested", Properties::default()),
        Field::container("profile", "object", Properties::default()),
        Field::new("price", "integer_range"),
    ]);
    let mut image = SemanticField::new("photo", [VectorField::accuracy(1, 512).unwrap()]);
    image.kind = FieldKind::Image;
    let fields = [
        SemanticField::new("title", [VectorField::accuracy(1, 128).unwrap()]),
        image,
    ];
    let mut body = Analysis::default().index_body(&props, 1, 0);
    body["mappings"]["_meta"]["_sigmie_fields"]["fields"]
        .as_array_mut()
        .unwrap()
        .extend([
            json!({"path":"title","vectors":[{"accuracy":1,"dimensions":128,"api":"test-embeddings"}]}),
            json!({"path":"photo","vectors":[{"accuracy":1,"dimensions":512,"api":"test-clip","field_type":"image"}]}),
        ]);
    body["mappings"]["properties"]["_embeddings"] = embedding_mapping(&fields, Engine::Elasticsearch).unwrap();
    client.put_index(&index, &body).await.unwrap();
    client.collection(&index).with_properties(props.clone()).with_refresh(Refresh::WaitFor).merge(&[
        Document::new(json!({"title":"Semantic mapping guide","photo":"https://example.com/pirates.jpg","suggest":"semantic mapping",
            "boost":2,"comments":[{"body":"Nested mapping comment"}]})).with_id("semantic-mapping"),
        Document::new(json!({"title":"Other guide","photo":"https://example.com/red-car.jpg","suggest":"other mapping",
            "boost":1,"comments":[{"body":"Other nested comment"}]})).with_id("other-mapping"),
    ]).await.unwrap();
    let raw = client.get_index(&index).await.unwrap().unwrap();
    let restored = Mappings::from_raw(&raw[&index]).unwrap();
    let mut search = Search::new(&restored.properties);
    search.query("Semantic");
    let result = search.execute(&client, &index).await.unwrap();
    client.delete_index(&index).await.unwrap();
    assert_eq!(result["total"], 1);
    assert_eq!(result["hits"][0]["_id"], "semantic-mapping");

    let semantic = restored.semantic_fields().unwrap();
    assert_eq!(
        semantic
            .iter()
            .filter(|field| !field.vectors.is_empty())
            .map(|field| field.path.as_str())
            .collect::<Vec<_>>(),
        ["title", "photo"]
    );
    let mut restored = restored.properties;
    assert_eq!(restored.boost_field().unwrap().0, "boost");
    assert_eq!(restored.fields_of_type("completion")[0].0, "suggest");
    let mut copy = restored.resolve("title").unwrap().0.clone();
    copy.name = "title_copy".into();
    restored.insert(copy);
    assert!(restored.resolve("title_copy").is_some());
    restored.remove("title_copy").unwrap();
    assert!(restored.resolve("title_copy").is_none());
    assert_eq!(restored.resolve("comments.body").unwrap().1, Some("comments"));

    for (field, invalid) in [
        ("metadata", json!("invalid")),
        ("published", json!("true")),
        ("items", json!("invalid")),
        ("profile", json!("invalid")),
        ("price", json!("invalid")),
        ("price", json!({"between":10})),
    ] {
        assert!(props.resolve(field).unwrap().0.validate(&invalid).is_err());
    }
    assert!(
        props
            .resolve("metadata")
            .unwrap()
            .0
            .validate(&json!({"valid":true}))
            .is_ok()
    );
    assert!(props.resolve("price").unwrap().0.validate(&json!({"gte":10})).is_ok());
    for name in ["items", "profile"] {
        assert!(!props.resolve(name).unwrap().0.has_fields());
    }
    let combo = props.resolve("searchable").unwrap().0;
    assert_eq!(combo.combo_sources().unwrap(), ["title", "body"]);
    assert_eq!(combo.exact_name("searchable"), None);
    assert!(combo.to_raw().is_null());
    let facets = parse_facets(&props, "price searchable", "").unwrap();
    assert_eq!(facets.errors.len(), 2);
}

#[test]
fn utility_field_helpers_keep_identifier_validation_and_query_field_names() {
    let html = Field::new("body", "html");
    let id = Field::new("id", "id");
    let name = Field::new("name", "name");
    assert_eq!(id.exact_name("id").as_deref(), Some("id"));
    assert_eq!(
        id.validate(&json!("abc")).unwrap_err(),
        "The field id mapped as identifier must be an integer"
    );
    assert!(id.validate(&json!(123)).is_ok());
    assert_eq!(name.names("name"), ["name", "name.name_text"]);
    let mut fields = Properties::new([
        html,
        id,
        name,
        Field::raw("metadata", json!({"type":"object","enabled":false})),
    ]);
    for engine in [Engine::Elasticsearch, Engine::OpenSearch] {
        let restored = Properties::from_raw(&fields.to_raw_for(engine));
        for (stage, properties) in [("fresh", &fields), ("restored", &restored)] {
            let parsed = sigmie::search::parse_filter_clause(properties, "id.sortable:7")
                .and_then(sigmie::search::Parsed::strict);
            assert_eq!(
                parsed,
                Ok(json!({"term":{"id.sortable":{"value":"7","boost":1}}})),
                "{engine:?} {stage}",
            );
        }
    }
    assert_eq!(
        fields.resolve("metadata").unwrap().0.to_raw(),
        json!({"type":"object","enabled":false})
    );
    for (field, input, query_count) in [("body", "hello", 1), ("name", "Nico", 4), ("metadata", "ignored", 0)] {
        let mut search = Search::new(&fields);
        search.fields = Some(vec![field.to_owned()]);
        search.query(input);
        assert_eq!(
            search.make_search().unwrap()["query"]
                .to_string()
                .matches(&format!("\"query\":\"{input}\""))
                .count(),
            query_count
        );
    }
    let body = fields.resolve("body").unwrap().0.clone();
    fields.insert(body.with_queries(|_, path, value| vec![sigmie::search::query::term(path, value)]));
    let mut search = Search::new(&fields);
    search.fields = Some(vec!["body".to_owned()]);
    search.query("manual");
    let request = search.make_search().unwrap();
    let clauses = field_clauses(&request["query"]["bool"]["must"][1]["bool"]["should"][0]);
    assert!(clauses.contains(&json!({"term":{"body":{"boost":1,"value":"manual"}}})));
}

#[test]
fn utility_mapping_and_aggregation_presets_keep_native_options() {
    use sigmie::search::aggregation::Aggregation;
    let props = Properties::new([
        Field::new("address", "address"),
        Field::new("code", "case_sensitive_keyword"),
        Field::new("published_at", "date").with_date_format("yyyy-MM-dd"),
        Field::new("created_at", "date_time").with_date_format("yyyy-MM-dd HH:mm:ss"),
        Field::new("location", "geo_point"),
        Field::new("path", "path"),
        Field::new("price", "price"),
        Field::new("tags", "tags"),
    ]);
    let raw = props.to_raw();
    assert!(raw["published_at"]["format"].as_str().unwrap().contains("yyyy-MM-dd"));
    assert!(
        raw["created_at"]["format"]
            .as_str()
            .unwrap()
            .contains("yyyy-MM-dd HH:mm:ss")
    );
    assert_eq!(
        props
            .resolve("location")
            .unwrap()
            .0
            .validate(&json!([{"lat":1.0}]))
            .unwrap_err(),
        "The field location mapped as geo_point must have valid lat and lon coordinates."
    );
    let mut search = Search::new(&props);
    search.facets = "code:10,asc".into();
    let response =
        json!({"hits":{"hits":[]},"aggregations":{"code":{"code":{"buckets":[{"key":"example","doc_count":2}]}}}});
    assert_eq!(
        search.format_response(&response, None, 200).unwrap()["facets"]["code"],
        json!({"example":2})
    );
    for (field, input, expected) in [
        ("address", "street", 2),
        ("path", "/docs/search", 2),
        ("price", "19.99", 0),
        ("tags", "#search", 3),
    ] {
        let mut search = Search::new(&props);
        search.fields = Some(vec![field.to_owned()]);
        search.query(input);
        assert_eq!(
            search.make_search().unwrap()["query"]
                .to_string()
                .matches(&json!(input).to_string())
                .count(),
            expected
        );
    }
    let date = Aggregation::auto_date_histogram("created_at", 10, "day").option("time_zone", json!("UTC"));
    assert_eq!(date.to_raw()["auto_date_histogram"]["time_zone"], "UTC");
    let grid = Aggregation::field("geohash_grid", "location").option("size", json!(5));
    assert_eq!(grid.to_raw()["geohash_grid"]["size"], 5);
    let bounds = json!({"min":0,"max":100});
    let histogram = Aggregation::histogram("price", 5.)
        .unwrap()
        .option("extended_bounds", bounds.clone());
    assert_eq!(histogram.to_raw()["histogram"]["extended_bounds"], bounds);
    for kind in ["cardinality", "min", "percentile_ranks", "percentiles", "stats", "sum"] {
        let metric = Aggregation::field(kind, "price").option("missing", json!(0));
        assert_eq!(metric.to_raw()[kind]["missing"], 0);
    }
    for kind in ["max_bucket", "min_bucket", "sum_bucket"] {
        let pipeline = Aggregation::pipeline(kind, json!("prices"));
        assert_eq!(pipeline.to_raw()[kind]["buckets_path"], "prices");
    }
}
