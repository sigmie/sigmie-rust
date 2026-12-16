use crate::json_fixture::{diff, diff_with, php_integral_float, pointer_key};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use sigmie::{
    engine::{BulkOperation, Client, Engine, Error, Refresh},
    search::{Parsed, Properties, Search, parse_facets, parse_filter, parse_filter_for_facet, parse_sort},
};

#[test]
fn scalar_comparisons_and_document_ids_keep_their_operator() {
    let properties = Properties::new([sigmie::search::Field::new("price", "integer")]);
    for (filter, expected) in [
        ("_id:1..9", json!({"ids":{"values":["1..9"],"boost":1}})),
        ("_id:..", json!({"ids":{"values":[".."],"boost":1}})),
    ] {
        let query = parse_filter(&properties, filter).unwrap().strict().unwrap();
        assert_eq!(query["bool"]["must"][0], expected, "{filter}");
    }

    for filter in ["price>=[1,2]", "price>=0..10"] {
        let parsed = parse_filter(&properties, filter).unwrap();
        assert_eq!(
            parsed.value["bool"]["must"][0],
            json!({"match_none":{"boost":1}}),
            "{filter}"
        );
        assert!(parsed.strict().is_err(), "{filter}");
    }
    assert!(parse_filter(&properties, "_id:3km[1,2]").unwrap().strict().is_err());
}

#[test]
fn wildcard_filters_accept_engine_fields_with_exact_values() {
    let properties = Properties::from_raw(&json!({
        "labels":{"type":"flattened"},
        "release":{"type":"version"},
        "title":{"type":"match_only_text","fields":{"keyword":{"type":"keyword"}}}
    }));
    for (input, field) in [
        ("labels:release*", "labels"),
        ("release:1.*", "release"),
        ("title:D*", "title.keyword"),
    ] {
        let query = parse_filter(&properties, input).unwrap().strict().unwrap();
        assert!(query["bool"]["must"][0]["wildcard"][field].is_object(), "{query}");
    }
}

fn capture() -> Value {
    serde_json::from_str(include_str!("../../parity/search/parser-capture.json")).unwrap()
}

fn fixture_search<'a>(row: &Value, properties: &'a Properties) -> Search<'a> {
    let input = &row["input"];
    let mut search = Search::new(properties);
    for query in input["query"].as_array().into_iter().flatten() {
        search.scoped_query(
            query["text"].as_str().unwrap(),
            query["weight"].as_f64().unwrap(),
            source_fields(&query["fields"]),
        );
    }
    search.fields = source_fields(&input["fields"]);
    let filters = input["filters"].as_str().unwrap();
    if let Some(facet) = input["facet_filter"].as_str() {
        search.filter_clauses.push(
            parse_filter_for_facet(properties, filters, facet)
                .unwrap()
                .strict()
                .unwrap(),
        );
    } else {
        search.filters = filters.into();
    }
    search.facets = input["facets"].as_str().unwrap().into();
    search.selection = input["selection"].as_str().unwrap().into();
    search.sort = input["sort"].as_str().unwrap().into();
    search.size = input["size"].as_u64().unwrap() as usize;
    search.offset(input["from"].as_u64().unwrap() as usize);
    search
}

fn source_fields(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()
        .map(|list| list.iter().map(|name| name.as_str().unwrap().into()).collect())
}

fn properties(row: &Value) -> Properties {
    fn mark(fields: &mut Properties, prefix: &str, paths: &[Value]) {
        for field in &mut fields.0 {
            let path = format!("{prefix}{}", field.name);
            field.disjunctive = paths.iter().any(|nested| nested == &path);
            mark(&mut field.children, &format!("{path}."), paths);
        }
    }

    let mut properties = Properties::from_raw(&row["blueprint"]);
    if let Some(path) = row["path"].as_str().filter(|p| !p.is_empty() && *p != "mappings") {
        properties = if row["nested_path"].as_str() == Some(path) {
            properties.with_nested_scope(path)
        } else {
            properties.with_name(path)
        };
    }
    mark(&mut properties, "", row["disjunctive"].as_array().unwrap());
    properties
}

pub(super) fn php_sort_number(path: &str, expected: &Value, actual: &Value) -> bool {
    let path: Vec<_> = path.split('/').collect();
    let geo_parameter = matches!(
        path.as_slice(),
        ["", "value", _, "_geo_distance", _, "lat" | "lon" | "0" | "1"]
            | ["", "value", _, "_script", "script", "params", "lat" | "lon" | "meters"]
    );
    geo_parameter && php_integral_float(expected, actual)
}

fn php_histogram_interval(path: &str, expected: &Value, actual: &Value) -> bool {
    (path.ends_with("/histogram/interval") || path.ends_with("/meta/interval")) && php_integral_float(expected, actual)
}

pub(super) fn php_empty_array_as_object(expected: &Value, actual: &Value) -> bool {
    matches!((expected, actual), (Value::Array(a), Value::Object(b)) if a.is_empty() && b.is_empty())
}

pub(super) fn php_facet_response(path: &str, expected: &Value, actual: &Value) -> bool {
    let path: Vec<_> = path.split('/').collect();
    match path.as_slice() {
        ["", "facets"] | ["", "facets", _] => php_empty_array_as_object(expected, actual),
        ["", "facets", _, "avg" | "min" | "max" | "sum"] => php_integral_float(expected, actual),
        _ => false,
    }
}

fn remove_redundant_required_matches(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if let Some(required) = object
                .get_mut("bool")
                .and_then(|query| query.get_mut("must"))
                .and_then(Value::as_array_mut)
                && required.iter().any(|clause| clause.get("match_all").is_none())
            {
                required.retain(|clause| clause.get("match_all").is_none());
            }
            for value in object.values_mut() {
                remove_redundant_required_matches(value);
            }
        }
        Value::Array(values) => values.iter_mut().for_each(remove_redundant_required_matches),
        _ => {}
    }
}

async fn insert(client: &Client, name: &str, row: &Value, schema: &Value) -> Result<(), Error> {
    let mut settings = row["index"]["settings"].as_object().cloned().unwrap_or_default();
    settings.insert("number_of_replicas".into(), json!(0));
    let mapping = if row["index"]["mappings"].is_object() {
        row["index"]["mappings"].clone()
    } else {
        json!({"properties":schema["blueprint"]})
    };
    client.create_index(name, &Value::Object(settings), &mapping).await?;
    let documents: Vec<_> = row["documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| BulkOperation::Index {
            id: Some(pair[0].as_str().unwrap().into()),
            source: pair[1].clone(),
        })
        .collect();
    client.bulk(name, &documents, Refresh::Immediate, false).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn php_parser_searches_replay_the_same_hits_and_facets() {
    let endpoint = std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap();
    let client = Client::new(&endpoint, Engine::Elasticsearch).unwrap();
    let run = format!(
        "sigmie-parser-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    );
    let mut fixtures = HashMap::new();
    let mut errors = vec![];
    let capture = capture();
    for row in capture["rows"].as_array().unwrap() {
        let fingerprint = row["dataset"].as_str().unwrap();
        let schema = &capture["schemas"][row["schema"].as_str().unwrap()];
        let index = if let Some(name) = fixtures.get(&fingerprint) {
            name
        } else {
            let name = format!("{run}-{}", fixtures.len());
            let name = fixtures.entry(fingerprint).or_insert(name);
            if let Err(error) = insert(&client, name, &capture["datasets"][fingerprint], schema).await {
                errors.push(format!("{} fixture: {error}: {:?}", row["case"], error.reason()));
                continue;
            }
            name
        };
        let properties = properties(schema);
        let search = fixture_search(row, &properties);
        let mut actual = match search.execute(&client, index).await {
            Ok(actual) => actual,
            Err(error) => {
                errors.push(format!(
                    "{} execute {}: {error}: {:?}",
                    row["case"],
                    row["input"],
                    error.reason()
                ));
                continue;
            }
        };
        let mut got: Vec<_> = actual["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["_id"].clone())
            .collect();
        let mut expected = row["hits"].as_array().unwrap().clone();
        if matches!(search.sort.as_str(), "" | "_score" | "_score:desc" | "_doc") {
            got.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
            expected.sort_by(|a, b| a.as_str().cmp(&b.as_str()));
        }
        if let Some(error) = diff(&json!(expected), &json!(got), "/hits") {
            errors.push(format!("{} {} {error}", row["case"], row["input"]));
        }
        if let Some(error) = diff(&row["total"], &actual["total"], "/total") {
            errors.push(format!("{} {} {error}", row["case"], row["input"]));
        }
        for (field, expected) in row["histogram_digest"].as_object().into_iter().flatten() {
            let mut histogram = actual["facets"][field]
                .as_object_mut()
                .and_then(|facet| facet.remove("histogram"))
                .unwrap_or(Value::Null);
            if let Some(buckets) = histogram.as_object_mut() {
                buckets.sort_keys();
            }
            let hash = ring::digest::digest(&ring::digest::SHA256, histogram.to_string().as_bytes());
            let hash = hash
                .as_ref()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            if expected != &hash {
                errors.push(format!(
                    "{} ${}/histogram: expected digest {expected}, got {hash}",
                    row["case"],
                    pointer_key("/facets", field),
                ));
            }
        }
        if let Some(error) = diff_with(&row["facets"], &actual["facets"], "/facets", &php_facet_response)
            .or_else(|| diff(&row["errors"], &actual["errors"], "/errors"))
        {
            errors.push(format!("{} {} {error}", row["case"], row["input"]));
        }
    }
    assert!(!fixtures.is_empty(), "the capture fixture must contribute documents");
    for name in fixtures.values() {
        if let Err(error) = client.delete_index(name).await {
            errors.push(format!("delete {name}: {error}"));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[test]
fn php_parser_calls_cover_typed_operands_diagnostics_and_bucket_syntax() {
    check_parser_calls(&capture());
}

#[test]
fn correctness_parser_contracts() {
    let capture = serde_json::from_str(include_str!("../../parity/search/correctness-parsers.json")).unwrap();
    check_parser_calls(&capture);
}

fn check_parser_calls(capture: &Value) {
    let mut failures = Vec::new();
    for row in capture["calls"].as_array().unwrap() {
        let mut properties = properties(&capture["schemas"][row["schema"].as_str().unwrap()]);
        // These upstream fields override PHP methods that Elasticsearch mappings cannot serialize.
        match row["case"].as_str() {
            Some("SearchCorrectnessTest::test_id_exact_filters_use_the_types_filter_field") => {
                let field = properties.0[0].clone().with_filter_subfield("sortable");
                properties.insert(field);
            }
            Some("SearchCorrectnessTest::test_custom_facet_receives_the_complete_parameter") => {
                let field = properties.0[0]
                    .clone()
                    .with_facet_aggregation(|path, name| Ok(json!({name:{"terms":{"field":path}}})));
                properties.insert(field);
            }
            _ => (),
        }
        let input = row["input"].as_str().unwrap();
        let action = row["action"].as_str().unwrap();
        let parsed = match action {
            "filter" => parse_filter(&properties, input),
            "facet_filter" => parse_filter_for_facet(&properties, input, row["selection"].as_str().unwrap()),
            "sort" => Ok(parse_sort(&properties, input)),
            "selection" => parse_facets(&properties, "", input).map(|p| Parsed {
                value: json!(p.selection),
                errors: p.selection_errors,
            }),
            "facet" => {
                let facet = if let Some(selection) = row["selection_input"].as_str() {
                    parse_facets(&properties, input, selection)
                } else {
                    sigmie::search::parse_facets_with_filter(&properties, input, row["selection"].as_str().unwrap())
                };
                facet.map(|p| Parsed {
                    value: p.aggregations,
                    errors: p.errors,
                })
            }
            _ => unreachable!(),
        };
        let strict = row["strict"] == true;
        let got = parsed.and_then(|parsed| {
            if strict {
                parsed.strict().map(|value| json!({"value":value,"errors":[]}))
            } else {
                Ok(json!({"value":parsed.value,"errors":parsed.errors}))
            }
        });
        let error = match got {
            Err(_) if row.get("rejected").is_some() => None,
            Err(error) => Some(format!("$/value: parser rejected the input: {error}")),
            Ok(got) if row.get("rejected").is_some() => {
                Some(format!("$/rejected: expected parser rejection, got {got}"))
            }
            Ok(got) => {
                let mut expected = row["value"].clone();
                let mut actual = got["value"].clone();
                // Pre-fix PHP capture expected dropping unconstrained OR branches in facet mode (bug #21)
                // and returning +Infinity for missing geo points in descending script sorts (bug #36).
                if row["case"].as_str()
                    == Some(
                        "SearchCorrectnessTest::test_facet_ignores_its_grouped_predicates_in_negations_and_alternatives",
                    )
                    && action == "facet_filter"
                    && input == "brand:acme OR color:red"
                {
                    expected = json!({"bool":{"boost":1,"must":[{"match_all":{"boost":1}}]}});
                }
                if action == "sort"
                    && matches!(
                        row["case"].as_str(),
                        Some(
                            "SearchCorrectnessTest::test_geo_sort_preserves_points_named_like_options"
                                | "SearchCorrectnessTest::test_geo_sort_option_names_keep_the_reference_point"
                        )
                    )
                    && let Some(clauses) = expected.as_array_mut()
                {
                    for clause in clauses {
                        if let Some(source) = clause
                            .pointer("/_script/script/source")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                        {
                            clause["_script"]["script"]["source"] = json!(source.replace(
                                "if (points.size() == 0) return Double.POSITIVE_INFINITY;",
                                "if (points.size() == 0) return params.ascending ? Double.POSITIVE_INFINITY : Double.NEGATIVE_INFINITY;"
                            ));
                        }
                    }
                }
                if action == "facet" {
                    // A facet's own selection is ignored. PHP and Rust can put
                    // its neutral match-all clause in different enclosing bools.
                    remove_redundant_required_matches(&mut expected);
                    remove_redundant_required_matches(&mut actual);
                }
                let difference = match action {
                    "sort" => diff_with(&expected, &actual, "/value", &php_sort_number),
                    "facet" => diff_with(&expected, &actual, "/value", &php_histogram_interval),
                    _ => diff(&expected, &actual, "/value"),
                };
                difference.or_else(|| diff(&row["errors"], &got["errors"], "/errors"))
            }
        };
        if let Some(error) = error {
            failures.push(format!("{} {action} {input:?} {error}", row["case"]));
        }
    }
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn completion_fields_reject_keyword_projections() {
    let field = sigmie::search::Field::new("suggest", "text").with_completion();
    assert_eq!(
        field.try_keyword().unwrap_err(),
        "Only unstructured text can be used as keyword"
    );
}

#[test]
fn invalid_ranges_are_reported_and_dense_histograms_reject_a_wider_interval() {
    let properties = Properties::from_raw(&json!({"price":{"type":"scaled_float","meta":{"type":"price"}}}));
    for (input, symbol) in [
        ("price>10", "gt"),
        ("price>=10", "gte"),
        ("price<10", "lt"),
        ("price<=10", "lte"),
    ] {
        let clause = parse_filter(&properties, input).unwrap().strict().unwrap();
        assert_eq!(clause["bool"]["must"][0]["range"]["price"][symbol], "10");
    }
    for input in ["price:..100", "price!=100"] {
        assert!(parse_filter(&properties, input).and_then(Parsed::strict).is_err());
    }
    let mut search = Search::new(&properties);
    search.facets = "price:10".into();
    let raw = json!({
        "hits":{"hits":[],"total":{"value":2}},
        "aggregations":{"price":{"price_histogram":{
            "buckets":[{"key":10,"doc_count":1},{"key":1e10,"doc_count":1}],
            "meta":{"interval":10}
        }}}
    });
    let sigmie::search::SearchError::FacetResponse(error) = search.format_response(&raw, None, 200).unwrap_err() else {
        panic!("Expected a facet response error");
    };
    assert!(
        error.contains("100,000") && error.contains("Use a larger interval"),
        "{error}"
    );
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_geo_order_and_large_filter_lists_match_php() {
    geo_and_large_lists("SIGMIE_TEST_ELASTICSEARCH", Engine::Elasticsearch).await;
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_geo_order_and_large_filter_lists_match_php() {
    geo_and_large_lists("SIGMIE_TEST_OPENSEARCH", Engine::OpenSearch).await;
}

async fn geo_and_large_lists(endpoint: &str, engine: Engine) {
    let client = Client::new(&std::env::var(endpoint).unwrap(), engine).unwrap();
    let root = format!(
        "sigmie-parser-geo-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    );
    let stores = format!("{root}-stores");
    let online = format!("{root}-webshops");
    let terms = format!("{root}-terms");
    let result = geo_and_terms_requests(&client, &stores, &online, &terms).await;
    for name in [&stores, &online, &terms] {
        if let Err(error) = client.delete_index(name).await {
            if error.status() != Some(404) {
                panic!("could not delete test index {name}: {error}");
            }
        }
    }
    let [geo_hits, term_hits] = result.unwrap();
    let ids = |response: Value| {
        response["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["_id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(geo_hits), ["berlin", "new-york", "online"]);
    assert_eq!(ids(term_hits), ["last"]);
}

async fn geo_and_terms_requests(client: &Client, stores: &str, online: &str, terms: &str) -> Result<[Value; 2], Error> {
    let stores_mapping = json!({"name":{"type":"text"}, "location":{"type":"geo_point"}});
    let online_mapping = json!({"name":{"type":"text"}});
    let terms_mapping = json!({"sku":{"type":"keyword"}});
    for (index, properties, documents) in [
        (
            stores,
            &stores_mapping,
            json!([
                ["new-york", {"name":"New York","location":{"lat":40.71,"lon":-74.0}}],
                ["berlin", {"name":"Berlin","location":{"lat":52.52,"lon":13.40}}]
            ]),
        ),
        (online, &online_mapping, json!([["online", {"name":"Online"}]])),
        (
            terms,
            &terms_mapping,
            json!([
                ["last", {"sku":"id-65537"}], ["other", {"sku":"other"}]
            ]),
        ),
    ] {
        insert(
            client,
            index,
            &json!({"index":{"mappings":{"properties":properties}},"documents":documents}),
            &Value::Null,
        )
        .await?;
    }
    let properties = Properties::from_raw(&stores_mapping);
    let mut geo = Search::new(&properties);
    geo.query("");
    geo.sort = "location[52.52,13.40]:km:asc".into();
    let geo = geo.execute(client, &format!("{stores},{online}")).await?;

    let properties = Properties::from_raw(&terms_mapping);
    let mut filter = Search::new(&properties);
    let list = (1..=65537).map(|id| format!("'id-{id}'")).collect::<Vec<_>>();
    filter.filters = format!("sku:[{}]", list.join(","));
    let terms = filter.execute(client, terms).await?;
    Ok([geo, terms])
}

#[test]
fn lenient_facet_parsing_retains_the_failing_factory_and_field_diagnostic() {
    let schema = Properties::new([sigmie::search::Field::new("broken_facet", "keyword")
        .with_facet_aggregation(|_, _| Err("Broken facet aggregation".into()))]);
    let facets = sigmie::search::parse_facets(&schema, "broken_facet", "").unwrap();
    assert_eq!(facets.aggregations, json!([]));
    assert_eq!(
        facets.errors,
        [json!({"message":"Broken facet aggregation","field":"broken_facet"})]
    );
}

#[test]
fn facet_and_filter_parser_security_and_precedence_regressions() {
    use sigmie::search::{Field, parse_facets_with_filter};

    // #10: Merging multiple nested brace clauses containing OR preserves grouping precedence.
    let nested_props = Properties::new([Field::container(
        "items",
        "nested",
        Properties::new([
            Field::new("color", "keyword"),
            Field::new("size", "keyword"),
            Field::new("brand", "keyword"),
        ]),
    )]);
    let merged = parse_facets(
        &nested_props,
        "items.brand",
        "items:{color:red OR color:blue} items:{size:L AND brand:nike}",
    )
    .unwrap();
    assert!(merged.selection_errors.is_empty(), "{:?}", merged.selection_errors);
    assert_eq!(
        merged.selection,
        "items:{((color:red OR color:blue) AND (size:L AND brand:nike))}"
    );
    let parsed_selection = parse_filter(&nested_props, &merged.selection)
        .unwrap()
        .strict()
        .unwrap();
    // Outer bool inside nested must have two conjuncts: the OR group and the AND group.
    let inner = &parsed_selection["bool"]["must"][0]["nested"]["query"]["bool"]["must"][0]["bool"]["must"];
    assert_eq!(inner.as_array().unwrap().len(), 2, "{parsed_selection}");
    assert!(inner[0]["bool"]["should"].is_array(), "{parsed_selection}");
    assert!(inner[1]["bool"]["must"].is_array(), "{parsed_selection}");

    // #18: Nested geo_distance qualifies the field path in parse_facets and stays in nested scope in parse_facets_with_filter.
    let geo_props = Properties::new([Field::container(
        "stores",
        "nested",
        Properties::new([Field::new("category", "keyword"), Field::new("location", "geo_point")]),
    )]);
    let geo_facets = parse_facets(&geo_props, "stores.category", "stores.location:10km[40,50]").unwrap();
    assert!(geo_facets.selection_errors.is_empty());
    assert!(geo_facets.errors.is_empty());
    let geo_filter = &geo_facets.aggregations["stores.category"]["aggs"]["stores.category"]["filter"];
    assert!(
        geo_filter.to_string().contains("\"stores.location\""),
        "expected qualified stores.location in geo_distance filter: {geo_filter}"
    );
    let geo_with_filter =
        parse_facets_with_filter(&geo_props, "stores.category", "stores.location:10km[40,50]").unwrap();
    assert_eq!(
        geo_with_filter.aggregations["stores.category"]["nested"]["path"],
        "stores"
    );
    let nested_geo = &geo_with_filter.aggregations["stores.category"]["aggs"]["stores.category"]["filter"];
    assert!(
        nested_geo
            .pointer("/bool/must/0/geo_distance/stores.location")
            .is_some(),
        "expected geo_distance inside stores nested scope: {geo_with_filter:?}"
    );

    // #19: Facet lexer splits values ending in '=' while keeping '<=' and '>=' attached.
    let eq_props = Properties::new([
        Field::new("token", "keyword"),
        Field::new("status", "keyword"),
        Field::new("price", "integer"),
    ]);
    let eq_facets = parse_facets(&eq_props, "status", "token:YWJj= status:active price >= 10 price <= 20").unwrap();
    assert!(
        eq_facets.selection_errors.is_empty(),
        "{:?}",
        eq_facets.selection_errors
    );
    assert_eq!(
        eq_facets.selection,
        "(token:YWJj=) AND (status:active) AND (price>=10 AND price<=20)"
    );

    // #20: Filter parser word() excludes <, >, . after or/and/not so field names work and malformed trailing clauses fail.
    let word_props = Properties::new([
        Field::new("not", "integer"),
        Field::new("or", "integer"),
        Field::new("status", "keyword"),
    ]);
    let not_field = parse_filter(&word_props, "not > 5").unwrap().strict().unwrap();
    assert_eq!(not_field["bool"]["must"][0]["range"]["not"]["gt"], "5");
    let and_not_field = parse_filter(&word_props, "status:active AND not > 5")
        .unwrap()
        .strict()
        .unwrap();
    assert_eq!(and_not_field["bool"]["must"][1]["range"]["not"]["gt"], "5");
    assert!(
        parse_filter(&word_props, "status:active or > 5").is_err(),
        "stray 'or > 5' after predicate must be a syntax error"
    );

    // #21: Facet mode collapses mixed OR to match_all when any alternative is unconstrained,
    // and resets constraint tracking so enclosing parens, NOT, and nested scopes stay unconstrained.
    let mixed = Properties::new([
        Field::new("brand", "keyword"),
        Field::new("color", "keyword"),
        Field::new("size", "keyword"),
        Field::container(
            "items",
            "nested",
            Properties::new([Field::new("color", "keyword"), Field::new("size", "keyword")]),
        ),
    ]);
    assert_eq!(
        parse_filter_for_facet(&mixed, "brand:acme OR color:red", "brand")
            .unwrap()
            .value,
        json!({"bool":{"boost":1,"must":[{"match_all":{"boost":1}}]}})
    );
    assert_eq!(
        parse_filter_for_facet(&mixed, "NOT ((color:red OR size:M))", "color")
            .unwrap()
            .value,
        json!({"bool":{"boost":1,"must":[{"match_all":{"boost":1}}]}})
    );
    assert_eq!(
        parse_filter_for_facet(&mixed, "items:{color:red OR size:M}", "items.color")
            .unwrap()
            .value,
        json!({"bool":{"boost":1,"must":[{"match_all":{"boost":1}}]}})
    );
    assert_eq!(
        parse_filter_for_facet(&mixed, "NOT items:{color:red OR size:M}", "items.color")
            .unwrap()
            .value,
        json!({"bool":{"boost":1,"must":[{"match_all":{"boost":1}}]}})
    );
    let other = parse_filter_for_facet(&mixed, "brand:acme OR color:red", "size")
        .unwrap()
        .value;
    assert_eq!(other["bool"]["should"].as_array().unwrap().len(), 2);

    // #36: Geo script sort places missing geo points last in descending order.
    let geo_sort_props = Properties::new([Field::new("order", "geo_point")]);
    let sorted = parse_sort(&geo_sort_props, "order[51,13]:km:desc").strict().unwrap();
    let script = sorted[0]["_script"]["script"]["source"].as_str().unwrap();
    assert!(
        script.contains("params.ascending ? Double.POSITIVE_INFINITY : Double.NEGATIVE_INFINITY"),
        "{script}"
    );
}
