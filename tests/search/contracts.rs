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
        .map(|s| {
            s.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| s.to_string())
        })
        .collect()
}

fn schema(row: &Value) -> Properties {
    let i = &row["input"];
    Properties::new(strings(&i["order"]).into_iter().map(|name| {
        let mut f = Field::raw(&name, i["schema"][&name].clone());
        fn reorder(field: &mut Field, parent: &str, order: &[String], disjunctive: &[String]) {
            let path = format!("{parent}{}", field.name);
            field.disjunctive = disjunctive.contains(&path);
            field.children.0.sort_by_key(|child| {
                order
                    .iter()
                    .position(|p| p == &format!("{path}.{}", child.name))
            });
            for child in &mut field.children.0 {
                reorder(child, &format!("{path}."), order, disjunctive);
            }
        }
        reorder(
            &mut f,
            "",
            &strings(&i["field_names"]),
            &strings(&i["disjunctive"]),
        );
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
    if i["engine"]
        .as_str()
        .is_some_and(|name| name.ends_with("Opensearch"))
    {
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

// PHP diagnostic arrays sometimes encode an empty engine object as an empty list.
fn diff(expected: &Value, actual: &Value, path: &str) -> Option<String> {
    if expected == actual {
        return None;
    }
    if let (Some(a), Some(b)) = (expected.as_f64(), actual.as_f64()) {
        if (a - b).abs() <= 1e-6 * a.abs().max(1.) {
            return None;
        }
    }
    if expected.as_array().is_some_and(|x| x.is_empty())
        && actual.as_object().is_some_and(|x| x.is_empty())
    {
        return None;
    }
    if let (Some(a), Some(b)) = (expected.as_array(), actual.as_array()) {
        if a.len() == b.len() {
            return a
                .iter()
                .zip(b)
                .enumerate()
                .find_map(|(i, (l, r))| diff(l, r, &format!("{path}/{i}")));
        }
    }
    if let (Some(a), Some(b)) = (expected.as_object(), actual.as_object()) {
        let keys = a.keys().chain(b.keys());
        for k in keys {
            if !a.contains_key(k) || !b.contains_key(k) {
                return Some(format!(
                    "{path}/{k}: expected {:?}, got {:?}",
                    a.get(k),
                    b.get(k)
                ));
            }
            if let Some(s) = diff(&a[k], &b[k], &format!("{path}/{k}")) {
                return Some(s);
            }
        }
        return None;
    }
    Some(format!("{path}: expected {expected}, got {actual}"))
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
fn captured_search_contracts() {
    let mut errors = vec![];
    for (n, row) in rows().enumerate() {
        if let Some(input) = row["parse_input"].as_str() {
            let parsed = sigmie::search::SearchInput::parse(input);
            assert_eq!(
                json!({"query_string":parsed.query,"filter_string":parsed.filters,"sort_string":parsed.sort}),
                row["parts"],
                "{}",
                row["case"]
            );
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
                        &fields_requested
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>(),
                        req["size"].as_u64().unwrap() as usize,
                    )
                    .unwrap();
            }
            let mut hit = json!({"inner_hits":inner["raw"]});
            registry.format(
                &mut hit,
                &serde_json::from_value(inner["names"].clone()).unwrap(),
            );
            if let Some(d) = diff(&inner["matches"], &hit["_matches"], "matches") {
                errors.push(format!("{n} {} {d}", row["case"]));
            }
            continue;
        }
        let props = schema(&row);
        let check = || -> Result<(), String> {
            let search = build(&row, &props)?;
            if let Some(request) = row.get("request") {
                let actual = search.build(false)?.value;
                if let Some(d) = diff(request, &actual, "") {
                    return Err(d);
                }
            } else {
                let expected = &row["expected"];
                let actual = search.format_response(
                    &row["raw"],
                    row.get("facet_raw").filter(|v| !v.is_null()),
                    expected["code"].as_u64().unwrap_or(200) as u16,
                )?;
                if let Some(d) = diff(expected, &actual, "") {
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
            if let Err(e) = client
                .create_index(entry, &settings, &data["mapping"])
                .await
            {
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
                    search.make_facet_search()?
                } else {
                    search.make_search()?
                };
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
                        agg,
                    ) {
                        return Err(diff);
                    }
                }
                formatted
            };
            if row["case"] == "SearchTest::test_a_search_without_properties_leaves_the_stored_vectors_out_of_the_hits" {
                let mut cursor=search.lazy(&client,name,1).await.map_err(|e|e.to_string())?;
                let hit=cursor.next_hit().await.map_err(|e|e.to_string())?.unwrap();
                assert_eq!(hit["_source"].get("_embeddings").is_some(),search.retrieve_embeddings);
                cursor.close().await.map_err(|e|e.to_string())?;
            }
            if row["case"] == "SearchTest::test_lazy_search_omits_highlights_inside_collapsed_groups" {
                let mut cursor=search.lazy(&client,name,1).await.map_err(|e|e.to_string())?;
                let hit=cursor.next_hit().await.map_err(|e|e.to_string())?.unwrap();
                let top=&hit["inner_hits"]["top"]["hits"]["hits"][0];
                assert_eq!(top["_id"],"older");
                assert!(top.get("highlight").is_none());
                cursor.close().await.map_err(|e|e.to_string())?;
                let mut multi=sigmie::search::MultiSearch::new();
                multi.add(name,"editions",search.clone());
                let mut lazy=multi.lazy(&client);
                let found=lazy.next_hit().await.map_err(|e|e.to_string())?.unwrap();
                assert_eq!(top,&found.raw["inner_hits"]["top"]["hits"]["hits"][0]);
            }
            if row["case"] == "SearchTest::hits_expose_matches_per_nested_path" && !row["input"]["inner"].as_array().unwrap().is_empty() {
                let hit = &actual["hits"][0];
                let matches = |path| sigmie::search::InnerHits::matches(hit, path);
                assert_eq!((matches("reviews").0, matches("reviews").1.len()), (10, 10));
                assert_eq!(
                    (matches("questions").0, matches("questions").1.len()),
                    (7, 5)
                );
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
            diff(&expected, &actual, "").map_or(Ok(()), Err)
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
    client
        .put_ingest_pipeline(&pipeline, &processors)
        .await
        .unwrap();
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
    client
        .create_index(&name, &settings, &mapping)
        .await
        .unwrap();
    let titles = [
        "Star Wars",
        "Lorem",
        "Star Trek",
        "Starbucks",
        "Starry Night",
    ];
    let phrases = [
        "nobel prize",
        "nobel prize",
        "nobel warriors",
        "nobel garden",
        "nobel night",
    ];
    let fruits = ["apple", "apple", "apple", "apply", ""];
    let docs:Vec<_>=(0..titles.len()).map(|i|BulkOperation::Index{id:Some(i.to_string()),source:json!({"title":titles[i],"completion":titles[i],"phrase":phrases[i],"fruit":fruits[i]})}).collect();
    client
        .bulk(&name, &docs, Refresh::Immediate, false)
        .await
        .unwrap();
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
            (
                "missing".into(),
                terms("missing", "frequency", "fruit", 1, "applf"),
            ),
            (
                "popular".into(),
                terms("popular", "score", "fruit", 1, "apply"),
            ),
            (
                "always".into(),
                terms("always", "score", "fruit", 1, "applf"),
            ),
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
    let found = client
        .search(&name, &json!({"size":0,"suggest":body}))
        .await;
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
    let partial = json!({"timed_out":true,"aggregations":{"category":{"category":{"buckets":[{"key":"atlas","doc_count":1}]}}}});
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
        (
            "title",
            100,
            "Field 'title' is not a nested field or inside one.",
        ),
        (
            "reviews.missing",
            100,
            "Field 'reviews.missing' does not exist.",
        ),
        ("reviews", 0, "Inner hits size must be at least 1."),
    ] {
        assert_eq!(
            search
                .inner_hits
                .request(&props, &[name], size)
                .unwrap_err(),
            message
        );
    }
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_OPENSEARCH"]
async fn opensearch_collapsed_cursors_keep_rank_selection_and_missing_groups() {
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_OPENSEARCH").unwrap(),
        Engine::OpenSearch,
    )
    .unwrap();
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
    client
        .bulk(&name, &docs, Refresh::Immediate, false)
        .await
        .unwrap();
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
            .each(&client, &name, 1, |hit| {
                groups.push(hit["_source"]["group"].clone())
            })
            .await?;
        assert_eq!(
            groups,
            vec![json!("C"), json!("B"), json!("A"), Value::Null]
        );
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
    client
        .bulk(&first, &docs, Refresh::Immediate, false)
        .await
        .unwrap();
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
            (
                "NOT location:10km[52.52,13.4]",
                vec!["new-york", "shared-id"],
            ),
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
        s.query("needle")
            .highlighting(&["body"], "<mark>", "</mark>");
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
    changed
        .inner_hits
        .request(&fields, &["reviews"], 3)
        .unwrap();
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
            body.pointer("/suggest/autocompletion/prefix")
                .and_then(Value::as_str),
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
    let props = Properties::new([
        Field::new("brand", "category"),
        Field::new("price", "number"),
    ]);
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
    for (index, group) in [
        ("books", "titles"),
        ("magazines", "articles"),
        ("albums", "titles"),
    ] {
        batch.raw(index, group, json!({}));
    }
    let raw = json!({"responses":[{"hits":{"total":5,"hits":[{"_id":"first","_source":{"title":"Atlas","year":2020}}]}},{"hits":{"total":{"value":5,"relation":"eq"},"hits":[{"_id":"second"}]}},{"hits":{"hits":[{"_id":"third"}]}}]});
    let result = batch.format_response(Engine::Elasticsearch, &raw).unwrap();
    assert_eq!(result.results[0].1["total"], 5);
    assert_eq!(result.results[1].1["total"], 5);
    assert_eq!(result.results[2].1["total"], Value::Null);
    assert_eq!(
        response_value(&result.results[0].1, "hits.0._id"),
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
    assert!(
        batch
            .format_response(Engine::Elasticsearch, &failed)
            .is_err()
    );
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
    assert_eq!(
        response_value(&groups, "titles.1._id"),
        Some(&json!("third"))
    );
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
        Field::new("sku", "keyword")
            .with_queries(|_, _, text| vec![json!({"term":{"canonical_sku":{"value":text}}})]),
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
    assert_eq!(
        rendered["suggest"]["autocompletion"]["completion"]["field"],
        "suggest"
    );
    assert_eq!(rendered["suggest"]["autocompletion"]["prefix"], "lamp");
    assert_eq!(
        rendered["highlight"]["fields"]["title"]["pre_tags"],
        json!(["{{"])
    );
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
    assert_eq!(
        rendered["highlight"]["fields"]["title"]["pre_tags"],
        json!(["<mark>"])
    );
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
    assert!(
        !render(search.clone()).await["query"]
            .to_string()
            .contains("fuzziness")
    );
    search.fields = Some(vec!["0".into()]);
    assert!(
        render(search).await["query"]
            .to_string()
            .contains("AUTO:3,6")
    );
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
        (json!([{"key":0,"doc_count":4},{"key":1,"doc_count":2}]), 1, json!({"0":4,"1":2})),
        (json!([{"key":0,"doc_count":4},{"key":50,"doc_count":9}]), 50, json!({"0":4,"50":9})),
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
    let properties=Properties::new([Field::new("brand","keyword"),Field::new("עיר","keyword"),Field::new("色","keyword")]);
    let facets=sigmie::search::parse_facets(&properties,"עיר\u{2009}色","").unwrap();
    assert_eq!(facets.fields,["עיר","色"]);
    let empty=json!({"hits":{"total":{"value":0},"hits":[]},"took":1});
    let messages=|s:&Search<'_>|s.format_response(&empty,Some(&empty),200).unwrap()["errors"].as_array().unwrap().iter().map(|e|e["message"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
    let mut search=Search::new(&properties);
    search.facets="brand unknown_facet".into();
    search.selection="unknown_filter:bad brand:Apple".into();
    assert_eq!(messages(&search),["Facet field 'unknown_filter' was not found.","Field unknown_facet does not exist."]);
    search.query("laptop");
    search.filters="nonexistent:\"x\"".into();
    search.facets="brand".into();
    search.selection="brand:'Apple'".into();
    assert_eq!(messages(&search)[0],"Field nonexistent does not exist.");
}

#[test]
fn raw_template_markers_preserve_unicode_per_occurrence_defaults_and_literals() {
    use sigmie::search::SearchTemplate;
    let source = SearchTemplate::source_from_raw(&json!({
        "first":r#"@query_string({"term":{"title":"one"}})@endquery_string"#,
        "second":r#"@query_string({"term":{"title":"two"}})@endquery_string"#,
        "query":{"bool":{"filter":r#"@filters({"term":{"category":"café"}})@endfilters"#}},
        "size":"@size(10)",
        "highlight":{"tag":"{{kept_as_text}}"}
    })).unwrap();
    assert_eq!(source.matches("{{#query_string}}").count(), 2);
    for term in ["one", "two"] {
        assert!(source.contains(&format!(r#"{{{{#query_string}}}}{{"term":{{"title":"{term}"}}}}{{{{/query_string}}}}"#)));
    }
    assert!(source.contains(r#"{{^filters}}{"term":{"category":"café"}}{{/filters}}"#));
    assert!(source.contains(r#""size":"@size(10)""#));
    assert!(source.contains(r#"\u007b\u007bkept_as_text}}"#));
}
