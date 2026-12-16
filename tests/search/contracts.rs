use super::parser_parity::{php_empty_array_as_object, php_facet_response};
use crate::json_fixture::{diff, diff_with, php_integral_float, pointer_key};
use serde_json::{Value, json};
use sigmie::{
    engine::{BulkOperation, Client, Engine, Refresh},
    search::{Field, Properties, Search},
};
use std::collections::BTreeMap;

fn rows() -> impl Iterator<Item = Value> {
    let mut lines = include_str!("../../parity/search/search-contracts.jsonl").lines();
    let tables: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    lines.map(move |line| {
        let mut row: Value = serde_json::from_str(line).unwrap();
        for (field, table) in [("input", "inputs"), ("dataset", "datasets")] {
            if let Some(id) = row[field].as_str() {
                row[field] = tables[table][id].clone();
            }
        }
        row
    })
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .map(|s| s.as_str().map(str::to_owned).unwrap_or_else(|| s.to_string()))
        .collect()
}

fn schema(row: &Value) -> Properties {
    let i = &row["input"];
    Properties::new(strings(&i["order"]).into_iter().map(|name| {
        let mut f = Field::raw(&name, i["schema"][&name].clone());
        fn reorder(field: &mut Field, parent: &str, order: &[String], disjunctive: &[String]) {
            let path = format!("{parent}{}", field.name);
            field.disjunctive = disjunctive.contains(&path);
            field
                .children
                .0
                .sort_by_key(|child| order.iter().position(|p| p == &format!("{path}.{}", child.name)));
            for child in &mut field.children.0 {
                reorder(child, &format!("{path}."), order, disjunctive);
            }
        }
        reorder(&mut f, "", &strings(&i["field_names"]), &strings(&i["disjunctive"]));
        if let Some(custom) = i["custom"].get(&name) {
            let custom = custom.clone();
            f.with_queries(move |_, _, text| custom[text].as_array().cloned().unwrap_or_default())
        } else {
            f
        }
    }))
    .with_name(i["scope"].as_str().unwrap_or(""))
}

fn build<'a>(row: &Value, props: &'a Properties) -> Result<Search<'a>, String> {
    let i = &row["input"];
    let mut s = Search::new(props);
    if i["engine"].as_str().is_some_and(|name| name.ends_with("Opensearch")) {
        s.engine = Engine::OpenSearch;
    }
    s.autocompletion = i["autocompletion"] != false;
    for q in i["queries"].as_array().unwrap() {
        s.scoped_query(
            q["text"].as_str().unwrap(),
            q["weight"].as_f64().unwrap(),
            q["fields"].as_array().map(|_| strings(&q["fields"])),
        );
    }
    s.filters = i["filters"].as_str().unwrap().into();
    s.facets = i["facets"].as_str().unwrap().into();
    s.selection = i["selection"].as_str().unwrap().into();
    s.sort = i["sort"].as_str().unwrap().into();
    s.fields = i["fields"].as_array().map(|_| strings(&i["fields"]));
    s.retrieve = i["retrieve"].as_array().map(|_| strings(&i["retrieve"]));
    s.retrieve_embeddings = i["retrieve_embeddings"] == true;
    s.text_multiplier = i["text_multiplier"].as_f64().unwrap_or(1.);
    s.except = strings(&i["except"]);
    s.no_results_on_empty = i["no_empty"] == true;
    s.no_keyword_search = i["no_keyword"] == true;
    s.min_score = i["min_score"].as_f64().unwrap_or_default();
    s.size = i["size"].as_u64().unwrap() as usize;
    s.offset(i["offset"].as_u64().unwrap() as usize);
    if let Some(after) = i["after"].as_array() {
        s.after(after.clone());
    }
    if let Some(name) = i["collapse"].as_str() {
        s.unique_by(name, i["top"].as_u64().unwrap() as usize);
    }
    if let Some(tags) = i["tags"].as_array() {
        let attrs = strings(&i["highlight"]);
        s.highlighting(
            &attrs.iter().map(String::as_str).collect::<Vec<_>>(),
            tags[0].as_str().unwrap(),
            tags[1].as_str().unwrap(),
        );
    }
    for r in i["inner"].as_array().unwrap() {
        let f = strings(&r["fields"]);
        s.inner_hits.request(
            props,
            &f.iter().map(String::as_str).collect::<Vec<_>>(),
            r["size"].as_u64().unwrap() as usize,
        )?;
    }
    s.aggregations = serde_json::from_value(i["aggs"].clone()).unwrap();
    s.filter_clauses = i["clauses"].as_array().unwrap().clone();
    s.weights = serde_json::from_value(i["weights"].clone()).unwrap();
    s.typo_fields = strings(&i["typo_fields"]);
    s.typo_limits = serde_json::from_value(i["typo_limits"].clone()).unwrap();
    s.autocomplete_prefix = i["autocomplete"].as_str().map(str::to_owned);
    s.autocomplete_size = i["autocomplete_size"].as_u64().unwrap() as u32;
    s.autocomplete_fuzzy = serde_json::from_value(i["autocomplete_fuzzy"].clone()).unwrap();
    Ok(s)
}

fn php_search_response(path: &str, expected: &Value, actual: &Value) -> bool {
    let Some(path) = path.strip_prefix("/expected") else {
        return false;
    };
    if path == "/facets" || path.starts_with("/facets/") {
        return php_facet_response(path, expected, actual);
    }

    let path: Vec<_> = path.split('/').collect();
    match path.as_slice() {
        ["", "hits", _, "_source"] => php_empty_array_as_object(expected, actual),
        ["", "max_score"]
        | ["", "hits", _, "_score"]
        | ["", "hits", _, "inner_hits", _, "hits", "max_score"]
        | ["", "hits", _, "inner_hits", _, "hits", "hits", _, "_score"]
        | ["", "autocomplete", _, "options", _, "_score"] => php_integral_float(expected, actual),
        _ => false,
    }
}

fn normalize_runtime(row: &mut Value) {
    fn hits(v: &mut Value) {
        if let Some(m) = v.as_object_mut() {
            m.remove("_index");
            if let Some(inner) = m.get_mut("inner_hits").and_then(Value::as_object_mut) {
                for g in inner.values_mut() {
                    for hit in g["hits"]["hits"].as_array_mut().into_iter().flatten() {
                        hits(hit);
                    }
                }
            }
        }
    }
    row.as_object_mut().unwrap().remove("processing_time_ms");
    for hit in row["hits"].as_array_mut().into_iter().flatten() {
        hits(hit);
    }
    for s in row["autocomplete"].as_array_mut().into_iter().flatten() {
        for o in s["options"].as_array_mut().into_iter().flatten() {
            hits(o);
        }
    }
}

#[test]
fn json_fixture_diff_reports_exact_values_and_only_allows_named_php_shapes() {
    let expected = json!({"facets": [], "hits": [{"_source": {"a/b~c": 9007199254740993_u64}}]});
    let mut actual = json!({"facets": {}, "hits": [{"_source": {"a/b~c": 9007199254740992_u64}}]});

    assert_eq!(
        diff(&expected, &actual, "/expected").as_deref(),
        Some("$/expected/facets: expected [], got {}"),
    );
    let integer_error = "$/expected/hits/0/_source/a~1b~0c: expected 9007199254740993, got 9007199254740992";
    assert_eq!(
        diff_with(&expected, &actual, "/expected", &php_search_response).as_deref(),
        Some(integer_error),
    );
    actual["hits"][0]["_source"]["a/b~c"] = json!(9007199254740993_u64);
    assert_eq!(diff_with(&expected, &actual, "/expected", &php_search_response), None);

    let expected = json!({"hits": [{"_score": 9007199254740993_u64}]});
    let rounded = json!({"hits": [{"_score": 9007199254740992.0}]});
    assert_eq!(
        diff_with(&expected, &rounded, "/expected", &php_search_response).as_deref(),
        Some("$/expected/hits/0/_score: expected 9007199254740993, got 9007199254740992.0"),
    );
    assert!(
        diff_with(
            &json!({"max_score": 0.0000001}),
            &json!({"max_score": 0.0000002}),
            "/expected",
            &php_search_response
        )
        .is_some()
    );
}

#[test]
fn captured_search_contracts() {
    let mut errors = vec![];
    for (n, row) in rows().enumerate() {
        if let Some(input) = row["parse_input"].as_str() {
            let parsed = sigmie::search::SearchInput::parse(input);
            let actual = json!({"query_string":parsed.query,"filter_string":parsed.filters,"sort_string":parsed.sort});
            if let Some(error) = diff(&row["parts"], &actual, "/parts") {
                errors.push(format!("{n} {} {error}", row["case"]));
            }
            continue;
        }
        if row.get("chunk").is_some() || row.get("direct").is_some() {
            continue;
        }
        if let Some(inner) = row.get("inner") {
            let fields = Properties::from_raw(&inner["schema"]);
            let mut registry = sigmie::search::InnerHits::default();
            for req in inner["requests"].as_array().unwrap() {
                let fields_requested = strings(&req["fields"]);
                registry
                    .request(
                        &fields,
                        &fields_requested.iter().map(String::as_str).collect::<Vec<_>>(),
                        req["size"].as_u64().unwrap() as usize,
                    )
                    .unwrap();
            }
            let mut hit = json!({"inner_hits":inner["raw"]});
            registry.format(&mut hit, &serde_json::from_value(inner["names"].clone()).unwrap());
            if let Some(d) = diff(&inner["matches"], &hit["_matches"], "/matches") {
                errors.push(format!("{n} {} {d}", row["case"]));
            }
            continue;
        }
        let props = schema(&row);
        let check = || -> Result<(), String> {
            let search = build(&row, &props)?;
            if let Some(request) = row.get("request") {
                let actual = search.build(false).map_err(|error| error.to_string())?.value;
                if let Some(d) = diff(request, &actual, "/request") {
                    return Err(d);
                }
            } else {
                let expected = &row["expected"];
                let actual = search
                    .format_response(
                        &row["raw"],
                        row.get("facet_raw").filter(|v| !v.is_null()),
                        expected["code"].as_u64().unwrap_or(200) as u16,
                    )
                    .map_err(|error| error.to_string())?;
                if let Some(d) = diff_with(expected, &actual, "/expected", &php_search_response) {
                    return Err(d);
                }
            }
            Ok(())
        };
        if let Err(d) = check() {
            errors.push(format!("{n} {} {d}", row["case"]));
        }
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn search_contracts_on_elasticsearch() {
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap(),
        Engine::Elasticsearch,
    )
    .unwrap();
    let prefix = format!(
        "sigmie-search-contract-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let mut datasets = BTreeMap::new();
    let mut errors = vec![];
    for (n, row) in rows().enumerate() {
        let Some(data) = row.get("dataset") else {
            continue;
        };
        let key = data.to_string();
        let name = if let Some(name) = datasets.get(&key) {
            name
        } else {
            let name = format!("{prefix}-{n}");
            let entry = datasets.entry(key).or_insert(name);
            let mut settings = data["settings"].clone();
            settings["number_of_replicas"] = json!(0);
            if let Err(e) = client.create_index(entry, &settings, &data["mapping"]).await {
                errors.push(format!("{n} {} creating index: {e:?}", row["case"]));
                continue;
            }
            let docs: Vec<_> = data["docs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| BulkOperation::Index {
                    id: Some(d[0].as_str().unwrap().into()),
                    source: d[1].clone(),
                })
                .collect();
            if !docs.is_empty() {
                if let Err(e) = client.bulk(entry, &docs, Refresh::Immediate, false).await {
                    errors.push(format!("{n} {} indexing: {e:?}", row["case"]));
                    continue;
                }
            }
            entry
        };
        let props = schema(&row);
        let check = async {
            let search = build(&row, &props)?;
            let mut actual = if let Some(which) = row["direct"].as_str() {
                let request = if which == "facet" {
                    search.make_facet_search()
                } else {
                    search.make_search()
                }
                .map_err(|error| error.to_string())?;
                client
                    .search(name, &request)
                    .await
                    .map_err(|e| format!("{e:?}"))?
                    .into_raw()
            } else if let Some(chunk) = row["chunk"].as_u64() {
                let mut cursor = search
                    .lazy(&client, name, chunk as usize)
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                let mut hits = vec![];
                while let Some(hit) = cursor.next_hit().await.map_err(|e| format!("{e:?}"))? {
                    hits.push(hit);
                }
                json!({"hits":hits})
            } else {
                let (response, formatted) = search
                    .execute_with_raw(&client, name)
                    .await
                    .map_err(|e| format!("{e:?}"))?;
                for agg in search.aggregations.keys() {
                    let actual = response.aggregation(agg);
                    let expected = row["raw"]["aggregations"].get(agg);
                    if let Some(diff) = diff(
                        expected.unwrap_or(&Value::Null),
                        actual.unwrap_or(&Value::Null),
                        &pointer_key("/raw/aggregations", agg),
                    ) {
                        return Err(diff);
                    }
                }
                formatted
            };
            if row["case"] == "SearchTest::test_a_search_without_properties_leaves_the_stored_vectors_out_of_the_hits" {
                let mut cursor = search.lazy(&client, name, 1).await.map_err(|e| e.to_string())?;
                let hit = cursor.next_hit().await.map_err(|e| e.to_string())?.unwrap();
                assert_eq!(hit["_source"].get("_embeddings").is_some(), search.retrieve_embeddings);
                cursor.close().await.map_err(|e| e.to_string())?;
            }
            if row["case"] == "SearchTest::test_lazy_search_omits_highlights_inside_collapsed_groups" {
                let mut cursor = search.lazy(&client, name, 1).await.map_err(|e| e.to_string())?;
                let hit = cursor.next_hit().await.map_err(|e| e.to_string())?.unwrap();
                let top = &hit["inner_hits"]["top"]["hits"]["hits"][0];
                assert_eq!(top["_id"], "older");
                assert!(top.get("highlight").is_none());
                cursor.close().await.map_err(|e| e.to_string())?;
                let mut multi = sigmie::search::MultiSearch::new();
                multi.add(name, "editions", search.clone());
                let mut lazy = multi.lazy(&client);
                let found = lazy.next_hit().await.map_err(|e| e.to_string())?.unwrap();
                assert_eq!(top, &found.raw["inner_hits"]["top"]["hits"]["hits"][0]);
            }
            if row["case"] == "SearchTest::hits_expose_matches_per_nested_path"
                && !row["input"]["inner"].as_array().unwrap().is_empty()
            {
                let hit = &actual["hits"][0];
                let matches = |path| sigmie::search::InnerHits::matches(hit, path);
                assert_eq!((matches("reviews").0, matches("reviews").1.len()), (10, 10));
                assert_eq!((matches("questions").0, matches("questions").1.len()), (7, 5));
                assert_eq!(matches("questions"), matches("questions.text"));
                assert_eq!(matches("answers").0, 6);
                assert_eq!(matches("missing"), (0, &[][..]));
            }
            let mut expected = row["expected"].clone();
            if row.get("direct").is_some() {
                for value in [&mut actual, &mut expected] {
                    value.as_object_mut().unwrap().remove("took");
                    normalize_runtime(&mut value["hits"]);
                }
            } else {
                normalize_runtime(&mut actual);
                normalize_runtime(&mut expected);
            }
            diff_with(&expected, &actual, "/expected", &php_search_response).map_or(Ok(()), Err)
        }
        .await;
        if let Err(e) = check {
            errors.push(format!("{n} {} {e}", row["case"]));
        }
    }
    for name in datasets.values() {
        let _ = client.delete_index(name).await;
    }
    assert!(errors.is_empty(), "{}", errors.join("\n"));
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn suggesters_and_ingest_pipeline() {
    use sigmie::search::query::{Suggester, suggest};
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap(),
        Engine::Elasticsearch,
    )
    .unwrap();
    let name = format!(
        "sigmie-suggest-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let pipeline = format!("{name}/titles");
    let processors = json!({"description":"0","processors":[{"set":{"field":"status","value":"indexed"}},{"script":{"source":"ctx.autocomplete = ctx.title + params.suffix","params":{"suffix":" search"}}}]});
    client.put_ingest_pipeline(&pipeline, &processors).await.unwrap();
    let simulated = client
        .simulate_ingest_pipeline(
            &pipeline,
            &json!({"docs":[{"_source":{"title":"First"}},{"_source":{"title":"Laravel Scout"}}]}),
        )
        .await;
    client.delete_ingest_pipeline(&pipeline).await.unwrap();
    let docs = simulated.unwrap();
    assert_eq!(docs["docs"][0]["doc"]["_source"]["title"], "First");
    assert_eq!(
        docs["docs"][1]["doc"]["_source"],
        json!({"title":"Laravel Scout","autocomplete":"Laravel Scout search","status":"indexed"})
    );

    let settings = json!({"number_of_shards":1,"number_of_replicas":0,"analysis":{"filter":{"grams":{"type":"shingle","min_shingle_size":2,"max_shingle_size":3}},"analyzer":{"phrase":{"type":"custom","tokenizer":"standard","filter":["lowercase","grams"]}}}});
    let mapping = json!({"properties":{"title":{"type":"text"},"completion":{"type":"completion"},"phrase":{"type":"text","analyzer":"phrase"},"fruit":{"type":"text"}}});
    client.create_index(&name, &settings, &mapping).await.unwrap();
    let titles = ["Star Wars", "Lorem", "Star Trek", "Starbucks", "Starry Night"];
    let phrases = [
        "nobel prize",
        "nobel prize",
        "nobel warriors",
        "nobel garden",
        "nobel night",
    ];
    let fruits = ["apple", "apple", "apple", "apply", ""];
    let docs: Vec<_> = (0..titles.len())
        .map(|i| BulkOperation::Index {
            id: Some(i.to_string()),
            source: json!({"title":titles[i],"completion":titles[i],"phrase":phrases[i],"fruit":fruits[i]}),
        })
        .collect();
    client.bulk(&name, &docs, Refresh::Immediate, false).await.unwrap();
    let terms = |mode: &str, sort: &str, field: &str, size, text: &str| {
        Suggester::Term {
            mode: mode.into(),
            sort: sort.into(),
        }
        .build(field, size, Some(text))
    };
    let body = suggest(
        None,
        [
            ("0".into(), terms("always", "score", "title", 5, "stary")),
            ("missing".into(), terms("missing", "frequency", "fruit", 1, "applf")),
            ("popular".into(), terms("popular", "score", "fruit", 1, "apply")),
            ("always".into(), terms("always", "score", "fruit", 1, "applf")),
            (
                "phrase".into(),
                Suggester::Phrase {
                    gram_size: Some(3),
                    highlight: Some(("<em>".into(), "</em>".into())),
                }
                .build("phrase", 3, Some("noble garden")),
            ),
            (
                "completion".into(),
                Suggester::Completion {
                    analyzer: None,
                    fuzzy: None,
                }
                .build("completion", 5, Some("st")),
            ),
        ],
    );
    assert_eq!(
        body["0"],
        json!({"term":{"field":"title","size":"5","sort":"score","suggest_mode":"always"},"text":"stary"})
    );
    let found = client.search(&name, &json!({"size":0,"suggest":body})).await;
    client.delete_index(&name).await.unwrap();
    let result = found.unwrap().into_raw();
    let options = |name: &str| {
        result["suggest"][name][0]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| o["text"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(options("0"), ["starry", "star"]);
    for key in ["missing", "popular", "always"] {
        assert_eq!(options(key), ["apple"]);
    }
    assert_eq!(options("phrase"), ["nobel garden"]);
    assert_eq!(
        result["suggest"]["phrase"][0]["options"][0]["highlighted"],
        "<em>nobel</em> garden"
    );
    assert_eq!(
        options("completion"),
        ["Star Trek", "Star Wars", "Starbucks", "Starry Night"]
    );
}

#[test]
fn response_paths_pagination_and_validation() {
    use sigmie::engine::response_value;
    let props = Properties::new([
        Field::new("category", "keyword"),
        Field::new("title", "text"),
        Field::raw(
            "reviews",
            json!({"type":"nested","properties":{"comment":{"type":"text"}}}),
        ),
    ]);
    let mut search = Search::new(&props);
    let raw = json!({"hits":{"total":11,"hits":[{"_id":"1","_source":{"title":"A"},"_score":1.5,"highlight":{"title.title_text":["<b>shoe</b>"]}},{"_id":"2","_index":"movies","_source":{"title":"B"}}]}});
    for (from, size, total, page, pages) in [
        (0, 10, 11, 1, 2),
        (10, 10, 11, 2, 2),
        (0, 2, 9007199254740993u64, 1, 4503599627370497u64),
    ] {
        search.offset(from);
        search.size = size;
        let mut raw = raw.clone();
        raw["hits"]["total"] = json!(total);
        let formatted = search.format_response(&raw, None, 200).unwrap();
        assert_eq!(formatted["page"], page);
        assert_eq!(formatted["total_pages"], pages);
        assert_eq!(response_value(&formatted, "hits.0._id"), Some(&json!("1")));
        assert_eq!(
            response_value(&formatted, "hits.0.highlight.title.title_text"),
            Some(&json!(["<b>shoe</b>"]))
        );
        assert_eq!(formatted["hits"][0]["_score"], 1.5);
        assert!(formatted["hits"][0].get("_index").is_none());
        assert_eq!(formatted["hits"][1]["_index"], "movies");
        assert!(formatted["hits"][1].get("_score").is_none());
        assert!(response_value(&formatted, "facets.missing").is_none());
    }
    let partial =
        json!({"timed_out":true,"aggregations":{"category":{"category":{"buckets":[{"key":"atlas","doc_count":1}]}}}});
    search.facets = "category".into();
    assert!(search.format_response(&raw, Some(&partial), 200).is_err());
    assert!(search.format_response(&partial, None, 200).is_err());
    search.filters = "nonexistent:'x'".into();
    assert!(!search.build(false).unwrap().errors.is_empty());
    assert!(search.make_search().is_err());
    search.filters.clear();
    search.selection = "nonexistent:'x'".into();
    assert!(search.make_facet_search().is_err());
    for (name, size, message) in [
        ("title", 100, "Field 'title' is not a nested field or inside one."),
        ("reviews.missing", 100, "Field 'reviews.missing' does not exist."),
        ("reviews", 0, "Inner hits size must be at least 1."),
    ] {
        assert_eq!(search.inner_hits.request(&props, &[name], size).unwrap_err(), message);
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_collapsed_cursors_keep_rank_selection_and_missing_groups() {
    let client = Client::new(&std::env::var("SIGMIE_TEST_OPENSEARCH").unwrap(), Engine::OpenSearch).unwrap();
    let name = format!(
        "sigmie-search-contract-os-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let mut group = Field::raw("group", json!({"type":"keyword"}));
    group.disjunctive = true;
    let props = Properties::new([group, Field::raw("status", json!({"type":"keyword"}))]);
    client
        .create_index(
            &name,
            &json!({"number_of_shards":1,"number_of_replicas":0}),
            &json!({"properties":props.to_raw()}),
        )
        .await
        .unwrap();
    let docs: Vec<_> = [
        ("1", json!({"group":"A","status":"allowed"})),
        ("2", json!({"group":"B","status":"allowed"})),
        ("3", json!({"group":"C","status":"allowed"})),
        ("4", json!({"status":"allowed"})),
        ("5", json!({"group":"D","status":"private"})),
    ]
    .into_iter()
    .map(|(id, source)| BulkOperation::Index {
        id: Some(id.into()),
        source,
    })
    .collect();
    client.bulk(&name, &docs, Refresh::Immediate, false).await.unwrap();
    let check = async {
        let mut search = Search::new(&props);
        search.filters = "status:'allowed'".into();
        search.sort = "group:desc".into();
        search.unique_by("group", 0);
        search.size = 1;
        let first = search.execute(&client, &name).await?;
        assert_eq!(first["hits"][0]["_source"]["group"], "C");
        assert_eq!(first["total_pages"], Value::Null);
        search.after(first["hits"][0]["sort"].as_array().unwrap().clone());
        let next = search.execute(&client, &name).await?;
        assert_eq!(next["hits"][0]["_source"]["group"], "B");
        let mut groups = Vec::new();
        search
            .each(&client, &name, 1, |hit| groups.push(hit["_source"]["group"].clone()))
            .await?;
        assert_eq!(groups, vec![json!("C"), json!("B"), json!("A"), Value::Null]);
        Ok::<(), sigmie::engine::Error>(())
    }
    .await;
    client.delete_index(&name).await.unwrap();
    check.unwrap();
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn heterogeneous_indices_and_oversized_highlights() {
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap(),
        Engine::Elasticsearch,
    )
    .unwrap();
    let prefix = format!(
        "sigmie-search-mixed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let first = format!("{prefix}-mapped");
    let second = format!("{prefix}-unmapped");
    let props = Properties::new([
        Field::raw("body", json!({"type":"text"})),
        Field::raw("location", json!({"type":"geo_point"})),
        Field::raw(
            "reviews",
            json!({"type":"nested","properties":{"rating":{"type":"integer"}}}),
        ),
    ]);
    let plain = Properties::new([Field::raw("body", json!({"type":"text"}))]);
    for (name, fields) in [(&first, &props), (&second, &plain)] {
        let mut settings = json!({"number_of_shards":1,"number_of_replicas":0});
        if name == &first {
            settings["analysis"] = json!({"analyzer":{"default":{"type":"custom","tokenizer":"standard","filter":["lowercase","german_normalization"]}}});
        }
        client
            .create_index(name, &settings, &json!({"properties":fields.to_raw()}))
            .await
            .unwrap();
    }
    let docs = vec![
        BulkOperation::Index {
            id: Some("shared-id".into()),
            source: json!({"location":{"lat":52.52,"lon":13.4},"reviews":[{"rating":5}],"body":format!("needle {}","lorem ".repeat(170_000))}),
        },
        BulkOperation::Index {
            id: Some("new-york".into()),
            source: json!({"location":{"lat":40.71,"lon":-74.0},"reviews":[{"rating":2}],"body":"tür"}),
        },
    ];
    client.bulk(&first, &docs, Refresh::Immediate, false).await.unwrap();
    client
        .bulk(
            &second,
            &[BulkOperation::Index {
                id: Some("shared-id".into()),
                source: json!({"body":"door"}),
            }],
            Refresh::Immediate,
            false,
        )
        .await
        .unwrap();
    let both = format!("{first},{second}");
    let result = async {
        let mut multilingual = Search::new(&plain);
        multilingual.query("door tur");
        multilingual.retrieve = Some(vec![]);
        assert_eq!(multilingual.execute(&client, &both).await?["total"], 2);
        for (filter, mut ids) in [
            ("location:10km[52.52,13.4]", vec!["shared-id"]),
            ("NOT location:10km[52.52,13.4]", vec!["new-york", "shared-id"]),
            ("reviews:{rating>3}", vec!["shared-id"]),
            ("NOT reviews:{rating>3}", vec!["new-york", "shared-id"]),
        ] {
            let mut s = Search::new(&props);
            s.filters = filter.into();
            s.retrieve = Some(vec![]);
            let found = s.execute(&client, &both).await?;
            let mut actual = found["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|hit| hit["_id"].as_str().unwrap())
                .collect::<Vec<_>>();
            actual.sort();
            ids.sort();
            assert_eq!(actual, ids);
        }
        let mut s = Search::new(&props);
        s.retrieve = Some(vec![]);
        s.query("needle").highlighting(&["body"], "<mark>", "</mark>");
        let found = s.execute(&client, &first).await?;
        assert_eq!(found["hits"][0]["_id"], "shared-id");
        assert!(
            found["hits"][0]["highlight"]["body"][0]
                .as_str()
                .unwrap()
                .starts_with("<mark>needle</mark> lorem")
        );
        let mut s = Search::new(&plain);
        s.retrieve = Some(vec![]);
        let mut indices = vec![];
        s.each(&client, &both, 1, |hit| {
            if hit["_id"] == "shared-id" {
                indices.push(hit["_index"].as_str().unwrap().to_string())
            }
        })
        .await?;
        indices.sort();
        assert_eq!(indices, vec![first.clone(), second.clone()]);
        Ok::<(), sigmie::engine::Error>(())
    }
    .await;
    client.delete_index(&first).await.unwrap();
    client.delete_index(&second).await.unwrap();
    result.unwrap();
}

#[test]
fn reusing_a_builder_and_its_clone() {
    let first = Properties::new([Field::new("other", "text")]);
    let fields = Properties::new([
        Field::new("title", "title"),
        Field::new("brand", "keyword"),
        Field::new("price", "number"),
        Field::new("suggest", "completion"),
        Field::raw(
            "reviews",
            json!({"type":"nested","properties":{"tag":{"type":"keyword"}}}),
        ),
    ]);
    let mut search = Search::new(&first);
    search.fields = Some(vec!["title".into()]);
    search.properties = &fields;
    search.query("shoe");
    search.filters = "reviews:{tag:'a'}".into();
    search.inner_hits.request(&fields, &["reviews"], 2).unwrap();
    search.size = 5;
    let original = search.make_search().unwrap();
    assert!(!original["query"].to_string().contains("other"));
    let mut changed = search.clone();
    changed.query("boot").unique_by("brand", 1).offset(40);
    changed.size = 99;
    changed.except = vec!["title".into()];
    changed
        .aggregations
        .insert("top".into(), json!({"max":{"field":"price"}}));
    changed.inner_hits.request(&fields, &["reviews"], 3).unwrap();
    let newer = changed.make_search().unwrap();
    assert_eq!(search.make_search().unwrap(), original);
    assert_eq!(newer["from"], 40);
    assert_eq!(newer["size"], 99);
    assert_eq!(newer["collapse"]["field"], "brand");
    assert_eq!(newer["aggs"]["top"]["max"]["field"], "price");
    assert!(newer["query"].to_string().contains("boot"));
    assert!(newer["query"].to_string().contains(r#""size":3"#));
    search.after(vec![json!(42)]);
    assert_eq!(search.make_search().unwrap()["search_after"], json!([42]));
    search.offset(10);
    assert!(search.make_search().unwrap().get("search_after").is_none());
    search.after(vec![json!(42)]).after(vec![]);
    assert_eq!(search.make_search().unwrap()["from"], 0);
    for value in ["st", "star", ""] {
        search.autocomplete_prefix = Some(value.into());
        let body = search.make_search().unwrap();
        assert_eq!(
            body.pointer("/suggest/autocompletion/prefix").and_then(Value::as_str),
            (!value.is_empty()).then_some(value)
        );
    }
    search.highlighting(&["title"], "<b>", "</b>");
    assert!(search.make_search().unwrap()["highlight"].is_object());
    search.highlighting(&[], "<b>", "</b>");
    assert!(search.make_search().unwrap().get("highlight").is_none());
}

#[test]
fn editable_requests_grouped_results_and_context() {
    use sigmie::{
        context::ContextComposer,
        engine::{Document, Hit, response_value},
        search::MultiSearch,
    };
    let props = Properties::new([Field::new("brand", "category"), Field::new("price", "number")]);
    let mut search = Search::new(&props);
    search.facets = "brand".into();
    search.sort = "price:desc".into();
    let mut request = search.make_request().unwrap();
    request
        .parse_post_filter(&props, "brand:acme")
        .unwrap()
        .sort_by(&props, "_doc")
        .unwrap();
    request.options["aggs"]["highest"] = json!({"max":{"field":"price"}});
    let raw = request.to_raw();
    assert_eq!(
        raw["post_filter"]["bool"]["must"][0]["term"]["brand.keyword"]["value"],
        "acme"
    );
    assert_eq!(raw["sort"], json!(["_doc"]));
    assert!(raw["aggs"]["brand"].is_object() && raw["aggs"]["highest"].is_object());

    let mut batch = MultiSearch::new();
    for (index, group) in [("books", "titles"), ("magazines", "articles"), ("albums", "titles")] {
        batch.raw(index, group, json!({}));
    }
    let raw = json!({"responses":[{"hits":{"total":5,"hits":[{"_id":"first","_source":{"title":"Atlas","year":2020}}]}},{"hits":{"total":{"value":5,"relation":"eq"},"hits":[{"_id":"second"}]}},{"hits":{"hits":[{"_id":"third"}]}}]});
    let result = batch.format_php_response(Engine::Elasticsearch, &raw).unwrap();
    assert_eq!(result.entries()[0].value()["total"], 5);
    assert_eq!(result.entries()[1].value()["total"], 5);
    assert_eq!(result.entries()[2].value()["total"], Value::Null);
    assert_eq!(
        response_value(result.entries()[0].value(), "hits.0._id"),
        Some(&json!("first"))
    );
    let groups = result.grouped_hits();
    assert_eq!(groups["titles"][0]["_id"], "first");
    assert_eq!(groups["titles"][1]["_id"], "third");
    assert_eq!(groups["articles"][0]["_id"], "second");
    assert!(
        batch
            .format_response(
                Engine::Elasticsearch,
                &json!({"status":400,"error":{"type":"x_content_parse_exception"}})
            )
            .is_err()
    );
    let mut failed = raw.clone();
    failed["responses"][1] = json!({"status":400,"error":"bad search"});
    assert!(batch.format_response(Engine::Elasticsearch, &failed).is_err());
    for (source, fields, expected) in [
        (
            result.hits()[0]["_source"].clone(),
            vec!["title"],
            json!({"title":"Atlas"}),
        ),
        (json!({"0":"zero"}), vec![], json!({"0":"zero"})),
        (
            json!({"rows":[{"0":"first"},{"0":"second"}]}),
            vec!["rows.0"],
            json!({"rows.0":["first","second"]}),
        ),
        (
            json!({"book.author":[{"name":"Ada"},{"name":"Grace"}]}),
            vec!["book.author.name"],
            json!({"book.author.name":["Ada","Grace"]}),
        ),
        (
            json!({"book.author":{"rank":1,"year":null},"book":{"author":{"name":"Ada","year":2000}}}),
            vec!["book.author.name", "book.author.year"],
            json!({"book.author.name":"Ada","book.author.year":null}),
        ),
    ] {
        let hit = Hit {
            document: Document::new(source),
            score: None,
            sort: vec![],
            fields: Value::Null,
            highlight: Value::Null,
            inner_hits: Value::Null,
            raw: Value::Null,
        };
        let text = ContextComposer {
            fields: &fields,
            ..Default::default()
        }
        .compose(&[hit]);
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), expected);
    }
    assert_eq!(response_value(&groups, "titles.1._id"), Some(&json!("third")));
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn template_defaults_render_with_literal_fields_and_delimiters() {
    use sigmie::search::SearchTemplate;
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap(),
        Engine::Elasticsearch,
    )
    .unwrap();
    let props = Properties::new([
        Field::new("0", "keyword"),
        Field::new("00", "text"),
        Field::new("rating", "number"),
        Field::new("title", "text"),
        Field::new("category", "keyword"),
        Field::new("suggest", "completion"),
        Field::new("sku", "keyword").with_queries(|_, _, text| vec![json!({"term":{"canonical_sku":{"value":text}}})]),
    ]);
    let render = |search| async {
        let template = SearchTemplate::new(search);
        let source = template.source().unwrap();
        let body = json!({"source":source,"params":SearchTemplate::params(json!({"query_string":"lamp"})).unwrap()});
        let response = client.render_template(&body).await.unwrap();
        response["template_output"].clone()
    };
    let mut search = Search::new(&props);
    search.highlighting(&["title"], "{{", "}}");
    search.filters = "category:'@sort(1)@endsort'".into();
    search.min_score = 1.0000000596046448;
    let rendered = render(search.clone()).await;
    assert_eq!(rendered["aggs"], json!({}));
    assert_eq!(rendered["suggest"]["autocompletion"]["completion"]["field"], "suggest");
    assert_eq!(rendered["suggest"]["autocompletion"]["prefix"], "lamp");
    assert_eq!(rendered["highlight"]["fields"]["title"]["pre_tags"], json!(["{{"]));
    assert_eq!(rendered["min_score"], 1.0000000596046448);
    assert!(rendered["query"].to_string().contains("@sort(1)@endsort"));
    assert!(rendered["query"].to_string().contains("canonical_sku"));
    search.sort = "0:desc rating:asc".into();
    search.facets = "0".into();
    search.autocompletion = false;
    search.retrieve = Some(vec![]);
    search.highlighting(&["title"], "<mark>", "</mark>");
    search.filters = "category:'a$1b'".into();
    let rendered = render(search).await;
    assert_eq!(rendered["sort"], json!([{"0":"desc"},{"rating":"asc"}]));
    assert!(rendered["aggs"].get("0").is_some());
    assert_eq!(rendered["_source"], false);
    assert!(rendered.get("suggest").is_none());
    assert_eq!(rendered["highlight"]["fields"]["title"]["pre_tags"], json!(["<mark>"]));
    assert!(rendered["query"].to_string().contains("a$1b"));
    let props = Properties::new([
        Field::new("0", "text"),
        Field::new("00", "text"),
        Field::raw(
            "items",
            json!({"type":"nested","properties":{"sku":{"type":"keyword"}}}),
        ),
    ]);
    let mut search = Search::new(&props);
    search.typo_fields = vec!["0".into()];
    search.fields = Some(vec!["00".into()]);
    assert!(!render(search.clone()).await["query"].to_string().contains("fuzziness"));
    search.fields = Some(vec!["0".into()]);
    assert!(render(search).await["query"].to_string().contains("AUTO:3,6"));
    let props = Properties::new([Field::raw(
        "0",
        json!({"type":"nested","properties":{"sku":{"type":"keyword"}}}),
    )]);
    let mut search = Search::new(&props);
    search.facets = "0.sku".into();
    let rendered = render(search).await;
    assert!(rendered["query"].to_string().contains(r#""path":"0""#));
    assert_eq!(rendered["aggs"]["0.sku"]["nested"]["path"], "0");
}

#[test]
fn formatting_keeps_zero_histogram_bounds_and_reports_an_empty_error_list() {
    let schema = Properties::new([Field::new("price", "price")]);
    let mut search = Search::new(&schema);
    search.facets = "price:1".into();
    for (buckets, upper, expected) in [
        (json!([{"key":0,"doc_count":4}]), 10, json!({"0":4})),
        (
            json!([{"key":0,"doc_count":4},{"key":1,"doc_count":2}]),
            1,
            json!({"0":4,"1":2}),
        ),
        (
            json!([{"key":0,"doc_count":4},{"key":50,"doc_count":9}]),
            50,
            json!({"0":4,"50":9}),
        ),
    ] {
        let raw = json!({
            "took":1, "hits":{"total":{"value":1,"relation":"eq"},"hits":[]},
            "aggregations":{"price":{
                "price_histogram":{"buckets":buckets},
                "price_min":{"value":0}, "price_max":{"value":upper}
            }}
        });
        let result = search.format_response(&raw, None, 200).unwrap();
        assert_eq!(result["errors"], json!([]));
        assert_eq!(result["facets"]["price"]["histogram"], expected);
    }
}

#[test]
fn facet_output_preserves_diagnostics_and_field_order() {
    let properties = Properties::new([
        Field::new("brand", "keyword"),
        Field::new("עיר", "keyword"),
        Field::new("色", "keyword"),
    ]);
    let facets = sigmie::search::parse_facets(&properties, "עיר\u{2009}色", "").unwrap();
    assert_eq!(facets.fields, ["עיר", "色"]);
    let empty = json!({"hits":{"total":{"value":0},"hits":[]},"took":1});
    let messages = |s: &Search<'_>| {
        s.format_response(&empty, Some(&empty), 200).unwrap()["errors"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["message"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let mut search = Search::new(&properties);
    search.facets = "brand unknown_facet".into();
    search.selection = "unknown_filter:bad brand:Apple".into();
    assert_eq!(
        messages(&search),
        [
            "Facet field 'unknown_filter' was not found.",
            "Field unknown_facet does not exist."
        ]
    );
    search.query("laptop");
    search.filters = "nonexistent:\"x\"".into();
    search.facets = "brand".into();
    search.selection = "brand:'Apple'".into();
    assert_eq!(messages(&search)[0], "Field nonexistent does not exist.");
}

#[tokio::test]
async fn search_can_reject_parser_diagnostics_before_execution() {
    use sigmie::engine::Error;
    use sigmie::search::SearchError;
    let properties = Properties::new([Field::new("brand", "keyword")]);
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    let mut search = Search::new(&properties);
    search.filters = "unknown_filter:desk".into();
    search.sort = "unknown_sort:asc".into();
    search.facets = "unknown_facet".into();
    assert!(search.build(false).unwrap().errors.len() >= 3);
    for request in [search.make_search(), search.make_facet_search()] {
        assert!(matches!(
            request,
            Err(SearchError::Diagnostic(diagnostic)) if diagnostic.field.as_deref() == Some("unknown_filter")
        ));
    }

    for (filter, sort, facets, field) in [
        (true, false, false, "unknown_filter"),
        (false, true, false, "unknown_sort"),
        (false, false, true, "unknown_facet"),
    ] {
        search.strict_filters = filter;
        search.strict_sort = sort;
        search.strict_facets = facets;
        let error = search.execute(&client, "catalog").await.unwrap_err();
        assert!(
            matches!(&error, Error::Search(SearchError::Diagnostic(diagnostic)) if diagnostic.message.contains(field)),
            "{error}"
        );
    }
}

#[test]
fn search_errors_distinguish_invalid_requests_from_invalid_responses() {
    use sigmie::search::SearchError;

    let properties = Properties::default();
    let mut search = Search::new(&properties);
    search.min_score = f64::NAN;
    assert!(matches!(search.build(false), Err(SearchError::Query(_))));
    search.min_score = 0.0;

    let partial = json!({"timed_out":true});
    let complete = json!({"hits":{"hits":[]}});
    assert!(matches!(
        search.format_response(&partial, None, 200),
        Err(SearchError::Response(_))
    ));
    assert!(matches!(
        search.format_response(&complete, Some(&partial), 200),
        Err(SearchError::FacetResponse(_))
    ));
}

#[test]
fn raw_template_markers_preserve_unicode_per_occurrence_defaults_and_literals() {
    use sigmie::search::SearchTemplate;
    let source = SearchTemplate::source_from_raw(&json!({
        "first":r#"@query_string({"term":{"title":"one"}})@endquery_string"#,
        "second":r#"@query_string({"term":{"title":"two"}})@endquery_string"#,
        "query":{"bool":{"filter":r#"@filters({"term":{"category":"café"}})@endfilters"#}},
        "literal_dollar":r#"@query_string({"match":{"title":{"query":"a$1b"}}})@endquery_string"#,
        "size":"@size(20)@endsize",
        "unterminated_size":"@size(10)",
        "literal_marker":r#"@filters({"term":{"category":"@size(1)"}})@endfilters"#,
        "highlight":{"tag":"{{kept_as_text}}"}
    }))
    .unwrap();
    assert_eq!(source.matches("{{#query_string}}").count(), 3);
    for term in ["one", "two"] {
        assert!(source.contains(&format!(
            r#"{{{{#query_string}}}}{{"term":{{"title":"{term}"}}}}{{{{/query_string}}}}"#
        )));
    }
    assert!(source.contains(r#"{{^filters}}{"term":{"category":"café"}}{{/filters}}"#));
    assert!(source.contains(r#"{{#query_string}}{"match":{"title":{"query":"a$1b"}}}{{/query_string}}"#));
    assert!(source.contains(r#""unterminated_size":"@size(10)""#));
    assert!(source.contains("{{#toJson}}size{{/toJson}}"));
    assert!(source.contains(r#"{{^filters}}{"term":{"category":"@size(1)"}}{{/filters}}"#));
    assert!(source.contains(r#"\u007b\u007bkept_as_text}}"#));
}

#[test]
fn utility_runtime_builders_keep_engine_settings_vector_and_query_options() {
    use sigmie::search::{
        aggregation::Aggregation,
        analysis::{Analysis, Component, mapping_filter},
        query::{boosted, function_score, match_all, text},
    };
    use sigmie::semantic::{FieldKind, Similarity, Strategy, VectorField};
    let category = Field::new("category", "category");
    let range = Field::new("span", "range");
    let properties = Properties::new([category, range]);
    assert_eq!(
        properties
            .resolve("category")
            .unwrap()
            .0
            .sort_name("category")
            .as_deref(),
        Some("category.sortable")
    );
    let facets = sigmie::search::parse_facets(&properties, "span", "").unwrap();
    assert_eq!(facets.aggregations, json!([]));
    assert_eq!(facets.errors[0]["field"], "span");

    let mut analysis = Analysis::default();
    analysis
        .configure(&json!({"default_pipeline":"ingest-pipeline","refresh_interval":"1s"}))
        .unwrap();
    analysis.register(Component::Analyzer, "simple", json!({"type":"simple"}));
    analysis.register(
        Component::TokenFilter,
        "phrase_shingles",
        json!({"type":"shingle","min_shingle_size":2,"max_shingle_size":3}),
    );
    analysis.register(
        Component::TokenFilter,
        "normalization",
        json!({"type":"german_normalization"}),
    );
    let mut pipeline = analysis.pipeline("custom");
    pipeline.token_filter("trim", json!({"type":"trim"})).unwrap();
    pipeline.char_filter("mapping", mapping_filter(&[("a", "b")])).unwrap();
    assert!(analysis.remove_stage(Component::Analyzer, "custom", Component::TokenFilter, "trim"));
    assert!(analysis.remove_stage(Component::Analyzer, "custom", Component::CharFilter, "mapping"));
    let body = analysis.index_body(&properties, 1, 0);
    let settings = &body["settings"];
    assert_eq!(
        (
            settings["number_of_shards"].as_u64(),
            settings["number_of_replicas"].as_u64()
        ),
        (Some(1), Some(0))
    );
    assert_eq!(settings["default_pipeline"], "ingest-pipeline");
    assert_eq!(settings["refresh_interval"], "1s");
    assert_eq!(settings["analysis"]["analyzer"]["simple"], json!({"type":"simple"}));
    assert_eq!(settings["analysis"]["analyzer"]["custom"]["filter"], json!([]));
    assert_eq!(settings["analysis"]["analyzer"]["custom"]["char_filter"], json!([]));
    assert_eq!(settings["analysis"]["filter"]["phrase_shingles"]["max_shingle_size"], 3);
    assert_eq!(
        settings["analysis"]["filter"]["normalization"]["type"],
        "german_normalization"
    );

    let mut vector = VectorField::accuracy(1, 128).unwrap();
    assert_eq!(vector.strategy(), Strategy::Concatenate);
    assert_eq!(vector.effective_similarity(&FieldKind::Text), Similarity::Cosine);
    vector.similarity = Some(Similarity::Euclidean);
    vector.m = Some(12);
    vector.ef_construction = Some(123);
    let semantic = sigmie::semantic::SemanticField::new("title", [vector]);
    let mapping = sigmie::semantic::embedding_mapping(&[semantic], Engine::Elasticsearch).unwrap();
    let raw = mapping["properties"]["title"]["properties"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap();
    assert!(raw.to_string().contains(r#""dims":128"#));
    assert!(raw.to_string().contains(r#""m":12"#));
    assert!(raw.to_string().contains(r#""ef_construction":123"#));

    let metric = Aggregation::field("missing", "title").to_raw();
    assert_eq!(metric, json!({"missing":{"field":"title"}}));
    assert_eq!(
        Aggregation::rate(Some("created_at"), Some("year")).to_raw(),
        json!({"rate":{"field":"created_at","unit":"year"}})
    );
    assert_eq!(
        text("match_phrase_prefix", "title", "prefix", None),
        json!({"match_phrase_prefix":{"title":{"query":"prefix","boost":1}}})
    );
    let score = boosted(function_score(match_all(), "return 1;", json!({}), "replace"), 2.).unwrap();
    assert_eq!(score["function_score"]["boost"], 2.0);
}

#[test]
fn scalar_filter_and_sort_contracts_keep_diagnostic_values_and_paths() {
    use sigmie::search::{parse_filter_clause, parse_inclusive_range, parse_sort_bytes, query::range_operator};
    let props = Properties::new([Field::new("price", "number"), Field::new("created_at", "datetime")]);
    let invalid = parse_sort_bytes(&props, &[0xff]);
    assert_eq!(invalid.value, json!([]));
    assert_eq!(
        invalid.errors,
        [json!({"message":"Sort expression contains invalid UTF-8."})]
    );
    assert!(parse_sort_bytes(&props, b"_doc:desc").errors.is_empty());
    assert_eq!(
        range_operator("!=").unwrap_err(),
        "Range operator `!=` could not be parsed."
    );
    assert_eq!(range_operator(">=").unwrap(), "gte");
    let range = parse_filter_clause(&props, "created_at>=-0001").unwrap();
    assert_eq!(range.value["range"]["created_at"]["gte"], -1);
    assert_eq!(
        parse_inclusive_range(&props, "price:1..now").unwrap_err(),
        "Invalid inclusive range 'price:1..now'."
    );
    let unknown = parse_filter_clause(&props, "missing:true").unwrap();
    assert!(unknown.value.is_null());
    assert_eq!(unknown.errors[0]["field"], "missing");
    let bad = parse_filter_clause(&props, "brand:[two words]").unwrap();
    assert!(bad.value.get("match_none").is_some());
    assert_eq!(bad.errors[0]["message"], "Invalid list item 'two words'.");
    let scoped = Properties::new([Field::new("status", "keyword")]).with_name("orders");
    let condition = parse_filter_clause(&scoped, "status:true").unwrap();
    assert_eq!(condition.value["term"]["orders.status"]["value"], true);
}

#[test]
fn facet_map_paths_keep_zero_values_and_null_extrema() {
    let props = Properties::new([Field::new("brand", "keyword"), Field::new("price", "price")]);
    let mut search = Search::new(&props);
    search.facets = "brand price".into();
    for bound in [Value::Null, json!(0.)] {
        let response = json!({"took":1,"hits":{"total":{"value":8,"relation":"eq"},"hits":[]},"aggregations":{
            "brand":{"doc_count":8,"brand":{"buckets":[{"key":"Apple","doc_count":5},{"key":"Dell","doc_count":3}]}},
            "price":{"price_histogram":{"buckets":[]},"price_min":{"value":bound},"price_max":{"value":bound}}
        }});
        let out = search.format_response(&response, Some(&response), 200).unwrap();
        assert_eq!(
            sigmie::engine::response_value(&out, "facets.brand"),
            Some(&json!({"Apple":5,"Dell":3}))
        );
        assert_eq!(
            sigmie::engine::response_value(&out, "facets").unwrap()["brand"]["Apple"],
            5
        );
        assert_eq!(out["facets"]["price"]["min"], bound);
        assert_eq!(out["facets"]["price"]["max"], bound);
    }
    let raw = json!({"took":1,"hits":{"total":{"value":4},"hits":[]},"aggregations":{"brand":{"doc_count":4,"brand":{"buckets":[{"key":"0","doc_count":4}]}}}});
    search.facets = "brand".into();
    let result = search.format_response(&raw, Some(&raw), 200).unwrap();
    assert_eq!(
        sigmie::engine::response_value(&result, "facets.brand")
            .unwrap()
            .to_string(),
        r#"{"0":4}"#
    );
    assert_eq!(result["facets"]["brand"].to_string(), r#"{"0":4}"#);
}

#[test]
fn ordered_highlights_and_sort_fields_keep_object_options() {
    use sigmie::search::query::Request;
    let mut request = Request::new();
    for (fields, expected) in [
        (json!({"title":[]}), json!({"title":{}})),
        (
            json!([{"title":[]},{"summary":[]}]),
            json!([{"title":{}},{"summary":{}}]),
        ),
        (
            json!([{"summary":{}},{"title":{"number_of_fragments":0}}]),
            json!([{"summary":{}},{"title":{"number_of_fragments":0}}]),
        ),
        (
            json!([{"matched_fields":["title"]}]),
            json!({"0":{"matched_fields":["title"]}}),
        ),
        (
            json!([{"options":[]},{"pre_tags":[]}]),
            json!([{"options":{}},{"pre_tags":{}}]),
        ),
        (
            json!([{"type":"plain","fragment_size":30}]),
            json!({"0":{"type":"plain","fragment_size":30}}),
        ),
        (
            json!([{"highlight_query":{"match_all":{}}}]),
            json!({"0":{"highlight_query":{"match_all":{}}}}),
        ),
    ] {
        request.highlight(json!({"fields":fields}));
        assert_eq!(request.to_raw()["highlight"]["fields"], expected);
    }
    for clauses in [
        vec![json!({"0":"desc"}), json!("brand"), json!({"1":{"order":"asc"}})],
        vec![json!({"1":{"order":"desc"}})],
        vec![json!({"1":{}})],
        vec![json!({"price":"desc"}), json!("_score")],
    ] {
        request.sort(clauses.clone());
        assert_eq!(request.to_raw()["sort"], json!(clauses));
    }
}

#[test]
fn restored_name_queries_use_only_mapped_prefix_fields_and_their_analyzers() {
    for (prefix, search_analyzer, expected_len) in [(false, None, 1), (false, Some("whitespace"), 1), (true, None, 4)] {
        let mut mapping = json!({"type":"text","analyzer":"standard","meta":{"type":"name"}});
        if prefix {
            mapping["fields"] = json!({"author_text":{"type":"text"}});
        }
        if let Some(analyzer) = search_analyzer {
            mapping["search_analyzer"] = json!(analyzer);
        }
        let field = Field::raw("author", mapping);
        assert_eq!(field.names("author").len(), if prefix { 2 } else { 1 });
        let props = Properties::new([field]);
        let mut search = Search::new(&props);
        search.query("Ada");
        let body = search.build(false).unwrap().value;
        fn find_clauses(v: &Value, out: &mut Vec<Value>) {
            if v.get("match").is_some()
                || v.get("match_phrase_prefix").is_some()
                || v.get("match_bool_prefix").is_some()
            {
                out.push(v.clone());
                return;
            }
            if let Some(map) = v.as_object() {
                for value in map.values() {
                    find_clauses(value, out);
                }
            }
            if let Some(list) = v.as_array() {
                for value in list {
                    find_clauses(value, out);
                }
            }
        }
        let mut clauses = vec![];
        find_clauses(&body["query"], &mut clauses);
        assert_eq!(clauses.len(), expected_len, "{body}");
        assert_eq!(
            clauses[0]["match"]["author"]["analyzer"],
            search_analyzer.unwrap_or("standard")
        );
        if prefix {
            assert_eq!(
                clauses[1]["match_phrase_prefix"]["author.author_text"]["analyzer"],
                "default"
            );
        }
    }
}

#[test]
fn nested_facet_alternatives_use_their_common_parent_or_root() {
    use sigmie::search::parse_facets_with_filter;
    let props = Properties::new([
        Field::raw(
            "orders",
            json!({"type":"nested","properties":{"state":{"type":"keyword"},"items":{"type":"nested","properties":{"sku":{"type":"keyword"}}}}}),
        ),
        Field::raw(
            "items",
            json!({"type":"nested","properties":{"sku":{"type":"keyword"},"color":{"type":"keyword"}}}),
        ),
    ]);
    let first = parse_facets_with_filter(&props, "orders.items.sku", "orders:{state:open OR state:closed}").unwrap();
    let outer = &first.aggregations["orders.items.sku"];
    assert_eq!(outer["nested"]["path"], "orders");
    assert!(outer["aggs"]["_nested"]["filter"].to_string().contains("\"should\""));
    assert_eq!(
        outer["aggs"]["_nested"]["aggs"]["_nested"]["nested"]["path"],
        "orders.items"
    );
    let invalid = parse_facets_with_filter(&props, "items.sku", "items.color:red OR broken").unwrap();
    let root = &invalid.aggregations["items.sku"];
    assert!(root.get("filter").is_some(), "{root}");
    assert_eq!(root["aggs"]["_nested"]["nested"]["path"], "items");
    // An unconstrained alternative on the target facet itself collapses the OR to match_all while keeping errors.
    let collapsed = parse_facets_with_filter(&props, "items.sku", "items.sku:book OR broken").unwrap();
    assert!(!collapsed.errors.is_empty());
    assert_eq!(
        collapsed.aggregations["items.sku"]["aggs"]["items.sku"]["filter"],
        json!({"bool":{"boost":1,"must":[{"match_all":{"boost":1}}]}})
    );
}
