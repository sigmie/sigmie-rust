use serde_json::{Value, json};
use sigmie::search::{analysis::Analysis, *};
fn fixtures() -> Value {
    serde_json::from_str(include_str!("../parity/golden/requests.json")).unwrap()
}
fn properties() -> Properties {
    Properties::new([
        Field::new("name", "text"),
        Field::new("description", "text"),
        Field::new("category", "text").keyword().sortable(),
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
        let r = parse_facets(
            &p,
            ex["facets"].as_str().unwrap(),
            ex["filter"].as_str().unwrap(),
        )
        .unwrap();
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
    s.from = 1;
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
        Field::new("text", "text").keyword(),
        Field::new("count", "integer"),
    ]);
    assert_eq!(p.to_raw(), f["facet_properties"]);
    let mut s = Search::new(&p);
    s.facets = "keyword count text".into();
    assert_eq!(
        s.query("").make_facet_search().unwrap(),
        f["search_stats_facets"]
    );
    assert_eq!(
        Search::new(&p).query("sport").make_search().unwrap()["query"],
        f["search_keyword_only"]
    );
}
#[test]
fn upstream_offline_parser_calls() {
    let fixture: Value =
        serde_json::from_str(include_str!("../parity/search/parsers.json")).unwrap();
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
        let ok = if row["rejected"] == true {
            got.is_err()
        } else {
            got.as_ref().is_ok_and(|v| {
                equivalent(&v["value"], &row["value"]) && v["errors"] == row["errors"]
            })
        };
        if !ok {
            failures.push(format!(
                "{} {} expected {}, got {:?}",
                row["case"], input, row, got
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn equivalent(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) if a.is_f64() || b.is_f64() => {
            a.as_f64() == b.as_f64()
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter()
                    .all(|(k, v)| b.get(k).is_some_and(|o| equivalent(v, o)))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| equivalent(a, b))
        }
        _ => left == right,
    }
}
#[test]
fn specialized_field_queries_and_mappings() {
    let oracle: Value =
        serde_json::from_str(include_str!("../parity/search/requests.json")).unwrap();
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
            let a = &body["query"]["function_score"]["query"]["bool"]["must"][1]["bool"]["should"]
                [0]["bool"]["should"][0]["function_score"]["query"];
            let b = &oracle["queries"][name]["function_score"]["query"]["bool"]["must"][1]["bool"]
                ["should"][0]["bool"]["should"][0]["function_score"]["query"];
            failures.push(format!("{name} actual {a} expected {b}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
#[test]
fn nested_facet_scopes() {
    let oracle: Value =
        serde_json::from_str(include_str!("../parity/search/requests.json")).unwrap();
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
    let oracle: Value =
        serde_json::from_str(include_str!("../parity/search/validation.json")).unwrap();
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
                row["case"], f.mapping, row["input"], row["repeat"], row["valid"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
#[test]
fn upstream_analysis_restoration() {
    use sigmie::search::analysis::{Component, restore_definition};
    let oracle: Value =
        serde_json::from_str(include_str!("../parity/search/restore.json")).unwrap();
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
            let alias = if row["case"]
                == "AnalysisAddressedTest::a_filter_type_named_two_stays_registered"
            {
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
            failures.push(format!(
                "{} expected {} got {got}",
                row["case"], row["output"]
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
