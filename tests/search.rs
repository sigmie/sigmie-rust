#[path = "support/json_fixture.rs"]
mod json_fixture;

#[path = "search/queries.rs"]
mod query_cases;

#[path = "search/mappings.rs"]
mod mapping_cases;

#[path = "search/analysis.rs"]
mod analysis_cases;

use serde_json::{Value, json};
use sigmie::search::{analysis::Analysis, *};
fn fixtures() -> Value {
    serde_json::from_str(include_str!("../parity/golden/requests.json")).unwrap()
}
fn properties() -> Properties {
    Properties::new([
        Field::new("name", "text"),
        Field::new("description", "text"),
        Field::new("category", "text").with_keyword().sortable(),
        Field::new("code", "keyword"),
        Field::new("active", "boolean"),
        Field::new("stock", "integer"),
        Field::new("price", "float"),
        Field::new("created_at", "date"),
        Field::new("color", "category"),
    ])
}
#[test]
fn golden_filters() {
    let p = properties();
    for (input, expected) in fixtures()["filters"].as_object().unwrap() {
        match parse_filter(&p, input) {
            Ok(parsed) => {
                assert_eq!(parsed.value, expected["query"], "{input}");
                assert_eq!(json!(parsed.errors), expected["errors"], "{input}");
            }
            Err(e) => assert_eq!(json!(e), expected["exception"], "{input}"),
        }
    }
}
#[test]
fn golden_sorts_and_facets() {
    let p = properties();
    let fixtures = fixtures();
    for (input, expected) in fixtures["sorts"].as_object().unwrap() {
        let r = parse_sort(&p, input);
        assert_eq!(r.value, expected["sort"], "{input}");
        assert_eq!(json!(r.errors), expected["errors"], "{input}");
    }
    for ex in fixtures["facets"].as_array().unwrap() {
        let r = parse_facets(&p, ex["facets"].as_str().unwrap(), ex["filter"].as_str().unwrap()).unwrap();
        assert_eq!(json!(r.selection), ex["filter_string"], "{ex}");
        assert_eq!(json!(r.selection_errors), ex["filter_errors"], "{ex}");
        assert_eq!(r.aggregations, ex["aggs"], "{ex}");
        assert_eq!(json!(r.errors), ex["errors"], "{ex}");
        assert_eq!(json!(r.fields), ex["fields"], "{ex}");
    }
}
#[test]
fn golden_high_level_requests() {
    let f = fixtures();
    let p = properties();
    assert_eq!(p.to_raw(), f["mappings"]);
    let index = Analysis::default().index_body(&p, 1, 2);
    assert_eq!(
        index["mappings"]["properties"],
        f["index_body"]["mappings"]["properties"]
    );
    assert_eq!(index["settings"], f["index_body"]["settings"]);
    let mut s = Search::new(&p);
    assert_eq!(s.make_search().unwrap(), f["search_empty"]);
    assert_eq!(s.query("mickey").make_search().unwrap(), f["search_plain"]);
    let mut s = Search::new(&p);
    s.fields = Some(vec!["name".into()]);
    s.retrieve = s.fields.clone();
    assert_eq!(
        s.scoped_query("mickey", 2., None).make_search().unwrap(),
        f["search_fields_weight"]
    );
    let mut s = Search::new(&p);
    s.filters = "active:true AND stock>=2".into();
    s.sort = "category:desc price:asc".into();
    s.size = 5;
    s.offset(1);
    assert_eq!(s.make_search().unwrap(), f["search_filter_sort"]);
    let mut s = Search::new(&p);
    s.facets = "color code".into();
    s.selection = "color:red".into();
    assert_eq!(s.make_search().unwrap(), f["search_facets"]);
    assert_eq!(s.make_facet_search().unwrap(), f["facet_search"]);
    let mut s = Search::new(&p);
    s.no_results_on_empty = true;
    assert_eq!(s.query("").make_search().unwrap(), f["search_noresults"]);
    let p = Properties::new([
        Field::new("keyword", "keyword"),
        Field::new("text", "text").with_keyword(),
        Field::new("count", "integer"),
    ]);
    assert_eq!(p.to_raw(), f["facet_properties"]);
    let mut s = Search::new(&p);
    s.facets = "keyword count text".into();
    assert_eq!(s.query("").make_facet_search().unwrap(), f["search_stats_facets"]);
    assert_eq!(
        Search::new(&p).query("sport").make_search().unwrap()["query"],
        f["search_keyword_only"]
    );
}
#[test]
fn upstream_offline_parser_calls() {
    let fixture: Value = serde_json::from_str(include_str!("../parity/search/parsers.json")).unwrap();
    let mut failures = vec![];
    for row in fixture["records"].as_array().unwrap() {
        let schema = &fixture["schemas"][row["schema"].as_str().unwrap()];
        let mut props = Properties::from_raw(&schema["mapping"]);
        fn apply(fields: &mut Properties, prefix: &str, paths: &Value) {
            for field in &mut fields.0 {
                let path = format!("{prefix}{}", field.name);
                field.disjunctive = paths.as_array().unwrap().contains(&json!(path));
                apply(&mut field.children, &format!("{path}."), paths);
            }
        }
        apply(&mut props, "", &schema["disjunctive"]);
        let input = row["input"].as_str().unwrap();
        let result = match row["action"].as_str().unwrap() {
            "filter" => parse_filter(&props, input),
            "sort" => Ok(parse_sort(&props, input)),
            "selection" => parse_facets(&props, "", input).map(|p| Parsed {
                value: json!(p.selection),
                errors: p.selection_errors,
            }),
            _ => unreachable!(),
        };
        let got = result.and_then(|p| {
            if row["strict"] == true {
                p.strict().map(|value| json!({"value":value,"errors":[]}))
            } else {
                Ok(json!({"value":p.value,"errors":p.errors}))
            }
        });
        let error = match got {
            Err(_) if row["rejected"] == true => None,
            Err(error) => Some(format!("$/value: parser rejected the input: {error}")),
            Ok(got) if row["rejected"] == true => Some(format!("$/rejected: expected parser rejection, got {got}")),
            Ok(got) => {
                let difference = if row["action"] == "sort" {
                    json_fixture::diff_with(&row["value"], &got["value"], "/value", &parser_parity::php_sort_number)
                } else {
                    json_fixture::diff(&row["value"], &got["value"], "/value")
                };
                difference.or_else(|| json_fixture::diff(&row["errors"], &got["errors"], "/errors"))
            }
        };
        if let Some(error) = error {
            failures.push(format!("{} {input:?} {error}", row["case"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn specialized_field_queries_and_mappings() {
    let oracle: Value = serde_json::from_str(include_str!("../parity/search/requests.json")).unwrap();
    let fields = [
        ("boost", "boost"),
        ("id", "identifier"),
        ("path", "path"),
        ("tags", "tags"),
        ("html", "html"),
        ("name", "name"),
        ("email", "email"),
        ("title", "title"),
        ("category", "category"),
        ("shortText", "short_text"),
        ("longText", "long_text"),
        ("searchableNumber", "searchable_number"),
        ("address", "address"),
        ("caseSensitiveKeyword", "case_sensitive_keyword"),
        ("datetime", "datetime"),
        ("price", "price"),
        ("completion", "completion"),
        ("searchAsYouType", "search_as_you_type"),
        ("range", "range"),
        ("geoPoint", "geo_point"),
        ("bool", "boolean"),
        ("image", "image"),
    ];
    let props = Properties::new(fields.iter().map(|(f, k)| Field::new(f, k)));
    assert_eq!(props.to_raw(), oracle["mappings"]);
    let mut failures = vec![];
    for (name, _) in fields {
        let mut s = Search::new(&props);
        s.fields = Some(vec![name.into()]);
        s.query("Hello World");
        let body = s.make_search().unwrap();
        if body["query"] != oracle["queries"][name] {
            let a = &body["query"]["function_score"]["query"]["bool"]["must"][1]["bool"]["should"][0]["bool"]["should"]
                [0]["function_score"]["query"];
            let b = &oracle["queries"][name]["function_score"]["query"]["bool"]["must"][1]["bool"]["should"][0]["bool"]
                ["should"][0]["function_score"]["query"];
            failures.push(format!("{name} actual {a} expected {b}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
#[test]
fn nested_facet_scopes() {
    let oracle: Value = serde_json::from_str(include_str!("../parity/search/requests.json")).unwrap();
    let props = Properties::new([
        Field::new("brand", "keyword"),
        Field::container(
            "orders",
            "nested",
            Properties::new([
                Field::new("status", "keyword"),
                Field::container(
                    "items",
                    "nested",
                    Properties::new([
                        Field::new("color", "keyword").disjunctive(),
                        Field::new("qty", "integer"),
                    ]),
                ),
            ]),
        ),
    ]);
    let mut failures = vec![];
    for (i, row) in oracle["nested"].as_array().unwrap().iter().enumerate() {
        let result = parse_facets(
            &props,
            row["facets"].as_str().unwrap(),
            row["selection"].as_str().unwrap(),
        );
        match result {
            Ok(parsed)
                if json!(parsed.selection) == row["parsed"]
                    && json!(parsed.selection_errors) == row["errors"]
                    && parsed.aggregations == row["aggs"] => {}
            other => failures.push(format!("{i}: {other:?}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
#[test]
fn upstream_field_validation() {
    let oracle: Value = serde_json::from_str(include_str!("../parity/search/validation.json")).unwrap();
    let mut failures = vec![];
    for row in oracle.as_array().unwrap() {
        let f = Field::raw(row["name"].as_str().unwrap(), row["mapping"].clone());
        let v = if let Some(n) = row["repeat"].as_u64() {
            json!(row["input"].as_str().unwrap().repeat(n as usize))
        } else {
            row["input"].clone()
        };
        let valid = f
            .validate_for(
                &v,
                if row["engine"] == "opensearch" {
                    sigmie::engine::Engine::OpenSearch
                } else {
                    sigmie::engine::Engine::Elasticsearch
                },
            )
            .is_ok();
        if valid != row["valid"].as_bool().unwrap() {
            failures.push(format!(
                "{} {} {} {} expected {}",
                row["case"],
                f.mapping_options(),
                row["input"],
                row["repeat"],
                row["valid"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
#[test]
fn upstream_analysis_restoration() {
    use sigmie::search::analysis::{Component, restore_definition};
    let oracle: Value = serde_json::from_str(include_str!("../parity/search/restore.json")).unwrap();
    let mut failures = vec![];
    for row in oracle.as_array().unwrap() {
        let input = &row["input"];
        let ty = row["type"].as_str().unwrap();
        let got = if ty == "analysis" {
            Analysis::from_raw(input.clone()).unwrap().to_raw()
        } else {
            let section = match ty {
                "tokenizer" => Component::Tokenizer,
                "char_filter" => Component::CharFilter,
                _ => Component::TokenFilter,
            };
            let alias = if row["case"] == "AnalysisAddressedTest::a_filter_type_named_two_stays_registered" {
                Some(match ty {
                    "filter" => "trim",
                    "tokenizer" => "whitespace",
                    _ => "html_strip",
                })
            } else {
                None
            };
            if let Some(m) = input.as_object() {
                Value::Object(
                    m.iter()
                        .map(|(k, v)| (k.clone(), restore_definition(section, v, alias).unwrap()))
                        .collect(),
                )
            } else {
                Value::Array(
                    input
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| restore_definition(section, v, alias).unwrap())
                        .collect(),
                )
            }
        };
        if got != row["output"] {
            failures.push(format!("{} expected {} got {got}", row["case"], row["output"]));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
// PHP QueryAddressedTest::test_function_score_keeps_null_prefixed_parameter_names
// PHP QueryAddressedTest::test_raw_wildcard_preserves_the_numeric_token
// PHP QueryAddressedTest::test_raw_script_accepts_params_deeper_than_php_decodes
// PHP QueryAddressedTest::test_raw_unsigned_long_keeps_its_exact_numeric_value
// PHP QueryAddressedTest::test_raw_clause_boost_scales_its_score
// PHP QueryAddressedTest::test_raw_script_retains_floating_point_division
// PHP QueryAddressedTest::test_raw_script_accepts_a_null_prefixed_parameter_name
fn raw_query_numbers_and_script_params() {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    let nested = format!(
        r#"{{"script":{{"script":{{"source":"true","params":{{"nested":{}1{}}}}}}}}}"#,
        "[".repeat(515),
        "]".repeat(515)
    );
    for raw in [
        r#"{"wildcard":{"sku":{"value":1.20}}}"#,
        r#"{"wildcard":{"sku":{"value":-0}}}"#,
        r#"{"term":{"sequence":18446744073709551615}}"#,
        r#"{"script":{"script":{"source":"params.x / 2 > 0","params":{"x":1.0}}}}"#,
        r#"{"script":{"script":{"source":"true","params":{"\u0000key":1}}}}"#,
        &nested,
    ] {
        let clause = query::raw(raw).unwrap();
        assert_eq!(
            STANDARD.decode(clause["wrapper"]["query"].as_str().unwrap()).unwrap(),
            raw.as_bytes()
        );
    }
    let raw = query::raw(r#"{"match":{"brand":"Apple"}}"#).unwrap();
    assert_eq!(
        query::boosted(raw, 3.).unwrap(),
        json!({"bool":{"boost":3.0,"must":{"match":{"brand":"Apple"}}}})
    );
    let params = json!({"\0key":3,"key":"\0key","x":1.0});
    assert_eq!(
        query::function_score(query::match_all(), "params.get(params.key)", params.clone(), "replace")["function_score"]
            ["script_score"]["script"]["params"],
        params
    );
    assert_eq!(
        query::raw(r#"{"term":{"brand":"-0"}}"#).unwrap(),
        json!({"term":{"brand":"-0"}})
    );
}

#[test]
// PHP QueryAddressedTest::test_geo_distance_accepts_numeric_coordinates
// PHP QueryAddressedTest::test_terms_boost_on_a_field_named_boost
// PHP QueryAddressedTest::test_default_text_queries_use_the_mapped_analyzer
// PHP QueryAddressedTest::test_phrase_suggester_uses_the_fields_shingle_size
// PHP QueryAddressedTest::a_suggester_named_text_keeps_the_term_clause
fn query_clause_options_and_suggesters() {
    use query::Suggester;
    assert_eq!(
        query::terms_with_boost("boost", &[json!("a")], 4.).unwrap(),
        json!({"bool":{"must":{"terms":{"boost":["a"]}},"boost":4.0}})
    );
    assert_eq!(
        query::geo_distance("pin", "10km", json!(51.49), json!(13.77))["geo_distance"]["pin"],
        json!({"lat":51.49,"lon":13.77})
    );
    for kind in ["match", "match_bool_prefix", "match_phrase", "match_phrase_prefix"] {
        assert!(
            query::text(kind, "brand", "New York", None)[kind]["brand"]
                .get("analyzer")
                .is_none()
        );
    }
    assert!(
        query::multi_match(&["brand"], "New York", None, None, None)["multi_match"]
            .get("analyzer")
            .is_none()
    );
    assert_eq!(
        query::match_query("brand", "New York", Some("default"), None, None)["match"]["brand"]["analyzer"],
        "default"
    );
    let phrase = |size| {
        Suggester::Phrase {
            gram_size: size,
            highlight: None,
        }
        .build("title", 5, Some("nobell peace price"))
    };
    assert!(phrase(None)["phrase"].get("gram_size").is_none());
    assert_eq!(phrase(Some(1))["phrase"]["gram_size"], 1);
    let term = || {
        Suggester::Term {
            mode: "missing".into(),
            sort: "score".into(),
        }
        .build("title", 5, None)
    };
    let raw = query::suggest(Some("0"), [("text".into(), term()), ("other".into(), term())]);
    assert_eq!(raw["text"]["text"], "0");
    assert_eq!(raw["other"]["text"], "0");
    assert_eq!(raw["text"]["term"]["field"], "title");
}

#[test]
// PHP FilterParserTest::test_a_large_quoted_list_keeps_every_value
// PHP FilterParserTest::test_a_large_nested_clause_parses
fn large_filter_lists_and_nested_fields() {
    let schema = Properties::new([
        Field::new("sku", "keyword"),
        Field::new("status", "keyword"),
        Field::container("variants", "nested", Properties::new([Field::new("sku", "keyword")])),
    ]);
    let list = (1..=30000)
        .map(|id| format!(r#""id-{id}""#))
        .collect::<Vec<_>>()
        .join(",");
    for (input, position, kind, field) in [
        (format!("sku:[{list}]"), 0, "terms", "sku"),
        (format!("_id:[{list}]"), 0, "ids", "values"),
        (format!("status:'open' AND\nsku:[{list}]"), 1, "terms", "sku"),
    ] {
        let body = parse_filter(&schema, &input).unwrap().strict().unwrap();
        let values = body["bool"]["must"][position][kind][field].as_array().unwrap();
        assert_eq!(values.len(), 30000);
        assert_eq!(values.last().unwrap(), "id-30000");
    }
    let values = (1..=3000).map(|id| format!("s{id}")).collect::<Vec<_>>();
    let raw = parse_filter(&schema, &format!("variants:{{ sku:[{}] }}", values.join(",")))
        .unwrap()
        .strict()
        .unwrap();
    assert_eq!(
        raw["bool"]["must"][0]["nested"]["query"]["bool"]["must"][0]["terms"]["variants.sku"],
        json!(values)
    );
    let values = (0..65537).map(|i| json!(i)).collect::<Vec<_>>();
    let raw = query::terms_with_boost("sku", &values, 4.).unwrap();
    let chunks = &raw["constant_score"]["filter"]["bool"]["should"];
    assert_eq!(chunks[0]["terms"]["sku"].as_array().unwrap().len(), 65536);
    assert_eq!(chunks[1]["terms"]["sku"], json!([65536]));
    assert_eq!(raw["constant_score"]["boost"], 4.0);
}

#[test]
// PHP AnalysisAddressedTest::test_literal_character_mapping_operands
// PHP AnalysisAddressedTest::test_literal_terms_in_synonym_rules
fn literal_analysis_rules() {
    use analysis::{Synonym, mapping_filter, synonyms};
    let mapping = mapping_filter(&[("\u{2028}", " "), ("\\", "a=>b\n")]);
    assert_eq!(
        mapping["mappings"],
        json!([r"\u2028 => \u0020", r"\\ => a\u003d>b\u000a"])
    );
    let terms = synonyms(
        &[
            Synonym::Equivalent(&["#hashtag", "hash,tag"]),
            Synonym::To {
                from: &["east,west", r"back\slash"],
                to: "a=>b",
            },
        ],
        false,
        true,
    );
    assert_eq!(
        terms["synonyms"],
        json!([r"\#hashtag, hash\,tag", r"east\,west, back\\slash => a\=>b"])
    );
}

#[test]
// PHP SearchCorrectnessTest::identical_nested_searches_keep_stable_unique_inner_hit_names
fn merged_nested_matches_and_totals() {
    let props = Properties::new([Field::container(
        "reviews",
        "nested",
        Properties::new([Field::new("comment", "text")]),
    )]);
    let mut search = Search::new(&props);
    search.inner_hits.request(&props, &["reviews.comment"], 2).unwrap();
    search.query("hello").query("world");
    let body = search.make_search().unwrap();
    fn names(raw: &Value, out: &mut Vec<String>) {
        if let Some(s) = raw.pointer("/nested/inner_hits/name").and_then(Value::as_str) {
            out.push(s.into());
        }
        match raw {
            Value::Object(o) => o.values().for_each(|v| names(v, out)),
            Value::Array(a) => a.iter().for_each(|v| names(v, out)),
            _ => {}
        }
    }
    let mut paths = Vec::new();
    names(&body, &mut paths);
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    let item = |offset, score, text| json!({"_nested":{"field":"reviews","offset":offset},"_score":score,"_source":{"comment":text}});
    let group = |items: Vec<Value>| json!({"hits":{"total":{"value":items.len(),"relation":"eq"},"hits":items}});
    let hits = json!({"hits":{"total":{"value":37,"relation":"eq"},"hits":[{"_id":"1","inner_hits":{
        &paths[0]:group(vec![item(1,1.0,"first"),item(2,2.0,"second")]),
        &paths[1]:group(vec![item(1,3.0,"first")]),"independent":{"hits":{"hits":[]}}
    }}]}});
    let result = search.format_response(&hits, None, 200).unwrap();
    assert_eq!(
        result["hits"][0]["_matches"]["reviews"],
        json!({"total":2,"items":[{"comment":"first","_offset":1},{"comment":"second","_offset":2}]})
    );
    assert_eq!(
        result["hits"][0]["inner_hits"],
        json!({"independent":{"hits":{"hits":[]}}})
    );
    assert_eq!(result["total_pages"], 2);
    let mut partial = hits;
    partial["hits"]["total"]["relation"] = json!("gte");
    assert!(search.format_response(&partial, None, 200).unwrap()["total_pages"].is_null());
    partial["timed_out"] = json!(true);
    assert!(search.format_response(&partial, None, 200).is_err());
}

#[test]
// PHP AliveCollectionCorrectnessTest::test_mapped_epoch_fields_accept_fractional_timestamps
fn test_mapped_epoch_fields_accept_fractional_timestamps() {
    let props = Properties::new([
        Field::raw(
            "released",
            json!({"type":"date","meta":{"type":"date_time"},"format":"epoch_second"}),
        ),
        Field::raw(
            "archived",
            json!({"type":"date","meta":{"type":"date"},"format":"epoch_millis"}),
        ),
    ]);
    let doc = json!({"released":-0.25,"archived":"1234.5"});
    props.validate_document(&doc).unwrap();
    assert_eq!(doc, json!({"released":-0.25,"archived":"1234.5"}));
    assert!(
        props
            .validate_document(&json!({"released":"9223372036854775.808"}))
            .is_err()
    );
    assert!(props.validate_document(&json!({"archived":1.1234567})).is_err());
}

#[test]
// PHP AggregationAddressedTest::test_term_filter_preserves_scalar_term_values
// PHP AggregationAddressedTest::term_filter_is_a_term_query_on_the_field
// PHP AggregationAddressedTest::test_unbounded_range_filter_keeps_the_field
// PHP AggregationAddressedTest::test_unbounded_range_bucket_is_an_object
// PHP AggregationAddressedTest::a_range_filter_on_field_zero_keeps_the_field
// PHP AggregationAddressedTest::empty_nested_omits_aggs
// PHP AggregationAddressedTest::test_bucket_aggregate_keeps_previous_subaggregations
// PHP AggregationAddressedTest::test_rate_can_use_a_daily_histogram_unit
// PHP AggregationAddressedTest::test_histograms_without_extended_limits_keep_native_bounds
// PHP AggregationAddressedTest::test_aggregation_sorts_preserve_sparse_clause_order
// PHP AggregationAddressedTest::test_bucket_sort_accepts_a_named_offset
// PHP AggregationAddressedTest::test_multi_terms_fields_remain_a_list_after_filtering
// PHP AggregationAddressedTest::test_union_terms_script_receives_a_list_after_filtering_fields
// PHP AggregationAddressedTest::a_bucket_selector_path_named_zero_keeps_its_name
// PHP AggregationAddressedTest::size_zero_is_sent
fn metric_bucket_and_pipeline_aggregation_bodies() {
    use aggregation::{Aggregation as A, Interval};
    for term in [json!(false), json!(0), json!(2.5), json!("active")] {
        assert_eq!(
            A::term_filter("status", term.clone()).to_raw()["filter"]["term"]["status"]["value"],
            term
        );
    }
    assert_eq!(
        A::range("price", [(None, None)]).to_raw()["range"]["ranges"],
        json!([{}])
    );
    assert_eq!(
        A::range_filter("price", Default::default()).to_raw(),
        json!({"filter":{"range":{"price":{}}}})
    );
    assert_eq!(
        A::range_filter("0", Default::default()).to_raw(),
        json!({"filter":{"range":{"0":{}}}})
    );
    assert_eq!(A::nested("items").to_raw(), json!({"nested":{"path":"items"}}));
    let nested = A::nested("items")
        .child("low", A::field("min", "items.price"))
        .child("high", A::field("max", "items.price"))
        .to_raw();
    assert_eq!(
        nested["aggs"],
        json!({"low":{"min":{"field":"items.price"}},"high":{"max":{"field":"items.price"}}})
    );
    let rate = A::rate(Some("amount"), Some("day"));
    let histogram = A::date_histogram("date", Interval::Fixed("1d"))
        .child("sales", rate)
        .to_raw();
    assert_eq!(
        histogram["aggs"]["sales"]["rate"],
        json!({"field":"amount","unit":"day"})
    );
    assert!(
        !histogram["date_histogram"]
            .as_object()
            .unwrap()
            .contains_key("extended_bounds")
    );
    assert!(
        A::histogram("price", 5.).unwrap().to_raw()["histogram"]
            .get("extended_bounds")
            .is_none()
    );
    let sort = vec![json!({"sales":"desc"}), json!({"price":"asc"})];
    assert_eq!(
        A::top_hits(1, Some(sort.clone()), None).to_raw()["top_hits"]["sort"],
        json!(sort)
    );
    assert_eq!(
        A::bucket_sort(sort.clone(), Some(4), Some(0)).to_raw(),
        json!({"bucket_sort":{"sort":sort,"size":0,"from":4}})
    );
    assert_eq!(
        A::multi_terms(&["brand", "model"]).to_raw()["multi_terms"]["terms"],
        json!([{"field":"brand"},{"field":"model"}])
    );
    assert_eq!(
        A::union_terms(&["brand", "model"]).to_raw()["terms"]["script"]["params"]["fields"],
        json!(["brand", "model"])
    );
    let selector = A::pipeline("bucket_selector", json!({"0":"sales>total"}))
        .option("script", json!("params.0 > 1"))
        .meta("0", json!("keep"))
        .to_raw();
    assert_eq!(selector["meta"], json!({"0":"keep"}));
    assert_eq!(selector["bucket_selector"]["buckets_path"], json!({"0":"sales>total"}));
    for (agg, kind) in [
        (A::terms("tag"), "terms"),
        (A::multi_terms(&["a", "b"]), "multi_terms"),
        (A::union_terms(&["a", "b"]), "terms"),
    ] {
        assert_eq!(agg.option("size", json!(0)).to_raw()[kind]["size"], 0);
    }
}

#[test]
// PHP SearchCorrectnessTest::test_large_hit_totals_count_the_last_page_exactly
// PHP SearchCorrectnessTest::collapsed_page_keeps_the_document_total_and_reports_unknown_pages
// PHP AggregationAddressedTest::price_facet_uses_the_requested_decimal_interval
// PHP AggregationAddressedTest::price_facet_keeps_distinct_fractional_bucket_bounds
fn page_and_price_facet_responses() {
    let props = Properties::new([Field::new("price", "price")]);
    let mut search = Search::new(&props);
    search.size = 2;
    search.facets = "price:0.5".into();
    let body = search.make_search().unwrap();
    assert_eq!(
        body["aggs"]["price"]["aggs"]["price_histogram"]["histogram"]["interval"],
        0.5
    );
    let response = json!({"hits":{"total":{"value":9007199254740993_u64,"relation":"eq"},"hits":[]},
        "aggregations":{"price":{"price_histogram":{"buckets":[{"key":0.0,"doc_count":4},{"key":0.5,"doc_count":7}]}}}});
    let result = search.format_response(&response, None, 200).unwrap();
    assert_eq!(result["facets"]["price"]["histogram"], json!({"0":4,"0.5":7}));
    assert_eq!(result["total_pages"], 4503599627370497_u64);
    search.unique_by("price", 0);
    let collapsed = search.format_response(&response, None, 200).unwrap();
    assert_eq!(collapsed["total"], result["total"]);
    assert!(collapsed["total_pages"].is_null());
}

#[test]
fn selecting_a_page_replaces_a_cursor_and_checks_offset_overflow() {
    let properties = Properties::default();
    let mut search = Search::new(&properties);
    search.after(vec![json!("last")]);

    let request = search.page(3, 5).unwrap().make_search().unwrap();
    assert_eq!(request["from"], 10);
    assert_eq!(request["size"], 5);
    assert!(request.get("search_after").is_none());
    assert!(search.page(0, 5).is_err());
    assert!(search.page(usize::MAX, 5).is_err());
    assert_eq!(search.make_search().unwrap(), request);
}

#[test]
// PHP SearchCorrectnessTest::test_group_hits_format_html_highlights
// PHP MappingsAddressedTest::test_html_keeps_highlight_around_plain_text
fn html_highlight_keeps_original_tags() {
    let props = Properties::new([Field::new("body", "html"), Field::new("group", "keyword")]);
    let mut search = Search::new(&props);
    search.unique_by("group", 2).highlighting(&["body"], "<em>", "</em>");
    let highlight = json!({"body":["<b><em>Hello</b></em>","<em>hi<a title='a>b'>there</a></em>","<em>left<!--comment-->right</em>"]});
    let raw = json!({"hits":{"hits":[{"highlight":highlight,"inner_hits":{"top":{"hits":{"hits":[{"highlight":highlight}]}}}}]}});
    let formatted = search.format_response(&raw, None, 200).unwrap();
    let hit = &formatted["hits"][0];
    assert_eq!(
        hit["highlight"]["body"],
        json!([
            "<b><em>Hello</em></b>",
            "<em>hi</em><a title='a>b'><em>there</em></a>",
            "<em>left</em><!--comment--><em>right</em>"
        ])
    );
    assert_eq!(
        hit["inner_hits"]["top"]["hits"]["hits"][0]["highlight"],
        hit["highlight"]
    );
    search.highlighting(&["body"], "[", "]");
    let raw = json!({"hits":{"hits":[{"highlight":{"body":["a [word]"]}}]}});
    assert_eq!(
        search.format_response(&raw, None, 200).unwrap()["hits"][0]["highlight"]["body"][0],
        "a [word]"
    );
}

#[test]
// PHP SearchCorrectnessTest::test_wildcard_keeps_literal_directory_separators
fn wildcard_directory_separators() {
    let props = Properties::new([Field::new("path", "keyword")]);
    let raw = parse_filter(&props, r#"path:"C:\Users\Ada*""#)
        .unwrap()
        .strict()
        .unwrap();
    assert_eq!(raw["bool"]["must"][0]["wildcard"]["path"]["value"], r"C:\\Users\\Ada*");
}

#[test]
// PHP SearchCorrectnessTest::test_weighting_a_field_keeps_the_custom_clause_boost
// PHP SearchCorrectnessTest::test_a_custom_match_keeps_zero_fuzziness_without_a_builder_override
// PHP SearchTest::filter_query_ands_a_hard_clause_with_the_string_filter
fn custom_field_queries_and_fixed_filters() {
    let original = json!({"term":{"sku":{"value":"book","boost":3}}});
    let captured = original.clone();
    let props = Properties::new([
        Field::new("sku", "keyword").with_queries(move |_, _, _| vec![captured.clone()]),
        Field::new("title", "text")
            .with_queries(|_, name, text| vec![query::match_query(name, text, None, None, Some("0"))]),
    ]);
    let mut search = Search::new(&props);
    search.query("book");
    search.weights.insert("sku".into(), 4.);
    search.filters = "sku:a OR sku:b".into();
    search.filter_clauses = vec![query::term("location", "local")];
    let body = search.make_search().unwrap();
    let must = &body["query"]["bool"]["must"];
    let hard = &must[0]["bool"]["filter"][0]["bool"]["filter"];
    assert_eq!(hard[0]["bool"]["should"].as_array().unwrap().len(), 2);
    assert_eq!(hard[1], query::term("location", "local"));
    let generated = &must[1]["bool"]["should"][0]["bool"]["should"][0]["function_score"]["query"]["bool"]["should"];
    assert_eq!(generated[1], json!({"bool":{"boost":4,"must":[original]}}));
    assert_eq!(generated[2]["match"]["title"]["fuzziness"], "0");
    assert!(
        SearchTemplate::new(search)
            .source()
            .unwrap()
            .contains(r#""fuzziness":"0""#)
    );
}

#[test]
// PHP SearchCorrectnessTest::test_a_custom_metric_and_facet_can_share_a_name
fn custom_metric_and_facet_collisions() {
    let props = Properties::new([Field::new("brand", "keyword"), Field::new("rating", "integer")]);
    let mut search = Search::new(&props);
    search.facets = "brand".into();
    search.aggregations.insert(
        "brand".into(),
        aggregation::Aggregation::field("max", "rating").to_raw(),
    );
    let aggs = &search.make_search().unwrap()["aggs"];
    assert_eq!(aggs.as_object().unwrap().len(), 2);
    let mut raw = json!({"aggregations":{}});
    for (name, agg) in aggs.as_object().unwrap() {
        raw["aggregations"][name] = if agg.get("max").is_some() {
            json!({"value":9})
        } else {
            json!({"doc_count":2,"brand":{"buckets":[{"key":"dell","doc_count":2}]}})
        };
    }
    assert_eq!(raw["aggregations"]["brand"], json!({"value":9}));
    assert_eq!(
        search.format_response(&raw, None, 200).unwrap()["facets"]["brand"],
        json!({"dell":2})
    );
}

#[test]
fn formats_mixed_multi_search_responses_and_rejects_failed_slots() {
    use sigmie::{
        engine::Engine,
        search::{MultiSearch, Properties, Search},
    };
    let properties = Properties::default();
    let mut batch = MultiSearch::new();
    batch.add("characters", "keyword", Search::new(&properties)).raw(
        "characters",
        "all",
        json!({"query":{"match_all":{}}}),
    );
    let hit = json!({"_id":"1","_source":{"name":"Mickey"}});
    let raw = json!({"responses":[
        {"hits":{"hits":[hit],"total":{"value":1,"relation":"eq"}}},
        {"hits":{"hits":[hit,{"_id":"2","_source":{"name":"Donald"},"fields":[],"inner_hits":{
            "comments":{"hits":{"hits":[{"_source":[],"highlight":[]}]}}
        }}],"total":2},"took":3,"_shards":{"successful":1,"total":1},"terminated_early":false}
    ]});
    let results = batch.format_php_response(Engine::Elasticsearch, &raw).unwrap();
    let second = results.entries()[1].value();
    assert_eq!(results.entries()[0].value()["hits"][0]["_source"]["name"], "Mickey");
    assert_eq!(second["total"], 2);
    assert_eq!(second["processing_time_ms"], 3);
    assert_eq!(second["_shards"], raw["responses"][1]["_shards"]);
    assert_eq!(second["timed_out"], false);
    assert_eq!(second["hits"].as_array().unwrap().len(), 2);
    assert_eq!(second["hits"][1]["fields"], json!({}));
    assert_eq!(
        second["hits"][1]["inner_hits"]["comments"]["hits"]["hits"][0],
        json!({"_source":{},"highlight":{}})
    );
    assert!(results.entries().get(2).is_none());
    for failure in [
        json!({"timed_out":true}),
        json!({"status":404}),
        json!({"error":{"type":"missing"}}),
    ] {
        let mut failed = raw.clone();
        failed["responses"][1] = failure;
        assert!(batch.format_response(Engine::OpenSearch, &failed).is_err());
    }
    assert!(
        batch
            .format_response(Engine::Elasticsearch, &json!({"responses":[]}))
            .is_err()
    );
}

#[test]
// PHP UnionTermsTest::it_keeps_declared_fields_in_params_and_uses_fixed_script_source
fn union_terms_uses_the_same_script_for_arbitrary_field_names() {
    use sigmie::search::aggregation::Aggregation;
    let names = ["champion_country", "runner_up's country"];
    let result = Aggregation::union_terms(&names)
        .option("size", json!(5))
        .option("order", json!({"metric":"desc"}))
        .child("metric", Aggregation::field("sum", "prize"))
        .to_raw();
    let terms = &result["terms"];
    assert_eq!(terms["script"]["params"]["fields"], json!(names));
    let source = terms["script"]["source"].as_str().unwrap();
    assert!(source.contains("params.fields"));
    assert_eq!(
        terms["script"]["source"],
        Aggregation::union_terms(&["different"]).to_raw()["terms"]["script"]["source"]
    );
    for name in names {
        assert!(!source.contains(name));
    }
    assert_eq!(terms["size"], 5);
    assert_eq!(terms["order"], json!({"metric":"desc"}));
    assert_eq!(result["aggs"]["metric"]["sum"]["field"], "prize");
}

#[test]
// PHP SearchCorrectnessTest::test_opensearch_semantic_template_guards_vectors_by_dimension
// PHP SearchCorrectnessTest::test_blank_template_query_uses_the_empty_search_fallback
// PHP SearchCorrectnessTest::test_unicode_template_embedding_parameter_expands
// PHP SearchCorrectnessTest::test_embedding_template_tags_match_literal_field_names
// PHP SearchCorrectnessTest::test_literal_embedding_marker_survives_source_selection
// PHP SearchCorrectnessTest::test_score_scripts_receive_exact_numeric_parameters
fn stored_hybrid_template_parameters_and_source() {
    use sigmie::engine::Engine;
    use sigmie::search::{Field, Properties, Search, SearchTemplate};
    use sigmie::semantic::{SemanticField, VectorField};

    let props = Properties::new([Field::new("東京", "text"), Field::new("cost[net]", "text")]);
    let mut template = SearchTemplate::new(Search::new(&props));
    template.search.engine = Engine::OpenSearch;
    template.search.retrieve = Some(vec!["@_embeddings_東京".into()]);
    template.semantic_threshold = 0.9999999999999999;
    for name in ["東京", "cost[net]"] {
        template.semantic_fields.push(SemanticField::new(
            name,
            [
                VectorField::accuracy(1, 128).unwrap(),
                VectorField::accuracy(1, 256).unwrap(),
            ],
        ));
    }
    let source = template.stored_script().unwrap();
    let source = source["script"]["source"].as_str().unwrap();
    for tag in ["_embeddings_東京", "_embeddings_cost[net]"] {
        assert!(source.contains(&format!("{{{{#toJson}}}}{tag}{{{{/toJson}}}}")));
        for dims in [128, 256] {
            assert!(source.contains(&format!("{{{{#_sigmie_embedding_dimensions.{tag}.{dims}}}}}")));
        }
    }
    assert!(source.contains(r#""_source":["@_embeddings_東京"]"#));
    assert!(source.contains(r#""threshold":0.9999999999999999"#));

    let params = SearchTemplate::params(json!({
        "query_string":" \t\u{a0}", "_embeddings_東京":vec![1.0;128],
        "_embeddings_cost[net]":"  CAFÉ  ","_embeddings_blank":"\0\u{2003}"
    }))
    .unwrap();
    assert_eq!(params["query_string"], "");
    assert_eq!(params["_embeddings_blank"], "");
    assert_eq!(params["_embeddings_cost[net]"], "  CAFÉ  ");
    assert_eq!(params["_sigmie_lowercase"]["_embeddings_cost[net]"], "  café  ");
    assert_eq!(
        params["_sigmie_embedding_dimensions"],
        json!({"_embeddings_東京":{"128":true}})
    );
    let params = SearchTemplate::params(json!({
        "query_string":"\0 STRASSE\u{2003}", "_embeddings_path":"İ ΟΣ"
    }))
    .unwrap();
    assert_eq!(params["_sigmie_boolean_field"], json!({"73747261737365":true}));
    assert_eq!(params["_sigmie_lowercase"]["_embeddings_path"], "i οσ");
}

#[path = "search/aggregation.rs"]
mod aggregation_parity;

#[path = "search/parsers.rs"]
mod parser_parity;

#[path = "search/contracts.rs"]
mod contracts;
