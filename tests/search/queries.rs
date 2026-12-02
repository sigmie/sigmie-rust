use serde_json::{Value, json};
use sigmie::engine::{BulkOperation, Client, Engine, Refresh};
use sigmie::search::{Field, Properties, aggregation::DateBound, analysis::Analysis, query::*};

#[test]
fn typed_date_range_preserves_the_instant_and_literal_formats() {
    let instant = |s: &str| DateBound::Date(s.parse().unwrap());
    let mixed = date_range(
        "day",
        [
            (">=", instant("2024-01-01T00:00:00Z")),
            (
                "<",
                DateBound::Formatted {
                    value: "02/01/2024".into(),
                    format: "dd/MM/uuuu".into(),
                },
            ),
        ],
    );
    assert_eq!(
        mixed["range"]["day"]["format"],
        "dd/MM/uuuu||strict_date_optional_time_nanos"
    );
    assert_eq!(mixed["range"]["day"]["lt"], "02/01/2024");
    let mixed = date_range(
        "day",
        [
            (">=", instant("2024-01-01T00:00:00Z")),
            ("<", DateBound::EpochMillis(1704153600000)),
        ],
    );
    assert_eq!(
        mixed["range"]["day"]["format"],
        "epoch_millis||strict_date_optional_time_nanos"
    );
    assert_eq!(mixed["range"]["day"]["lt"], 1704153600000_i64);
    for (input, output) in [
        ("2024-03-01T00:00:00.123400+19:00", "2024-02-29T05:00:00.123400+00:00"),
        ("2040-02-29T12:34:56.123456+05:45", "2040-02-29T12:34:56.123456+05:45"),
        ("+10000-01-01T00:00:00Z", "+10000-01-01T00:00:00.000000+00:00"),
    ] {
        let query = date_range("day", [(">=", instant(input))]);
        assert_eq!(query["range"]["day"]["gte"], output);
        assert_eq!(
            query["range"]["day"]["format"],
            if input.starts_with('+') {
                "uuuu-MM-dd'T'HH:mm:ss.SSSSSSXXX"
            } else {
                "strict_date_optional_time_nanos"
            }
        );
    }
}

#[test]
fn query_weights_filters_and_numeric_field_names_preserve_the_dsl() {
    let pin = geo_distance("pin", "10km", json!("1"), json!("2"));
    for (clause, weight, ptr) in [
        (range("price", [(">=", json!(30))]), 2.5, "/range/price/boost"),
        (fuzzy("title", "abc"), 3.5, "/fuzzy/title/boost"),
        (
            text("match_bool_prefix", "title", "blue w", Some("standard")),
            1.5,
            "/match_bool_prefix/title/boost",
        ),
        (pin, 4.0, "/geo_distance/boost"),
        (
            function_score(match_all(), "params.weight", json!({"weight":1.5}), "multiply"),
            2.0,
            "/function_score/boost",
        ),
    ] {
        let clause = boosted(clause, weight).unwrap();
        assert_eq!(clause.pointer(ptr).unwrap(), weight);
    }
    let values = [json!(1), json!(3)];
    let filters = json!([term("0", "x"), exists("title")]);
    let es = knn(Engine::Elasticsearch, "field", json!(values), 1, 10, &filters, 1.);
    assert_eq!(es["knn"]["query_vector"], json!([1, 3]));
    assert_eq!(es["knn"]["filter"][0]["term"]["0"]["value"], "x");
    let os = knn(Engine::OpenSearch, "0", json!(values), 1, 10, &json!([]), 1.);
    assert_eq!(os["knn"]["0"], json!({"vector":[1,3],"k":1,"boost":1.0}));
    assert_eq!(terms("boost", &values)["terms"], json!({"boost":[1,3]}));
    let mut request = Request::new();
    request
        .set("track_total_hits", json!(false))
        .query(term("status", "paid"));
    let before = request.to_raw();
    assert!(request.parse(&Properties::default(), "missing:1").is_err());
    assert_eq!(request.to_raw(), before);
    let mut separate = request.clone();
    separate.set("track_total_hits", json!(0)).query(term("status", "open"));
    assert_eq!(separate.to_raw()["track_total_hits"], 0);
    assert_eq!(request.to_raw()["track_total_hits"], false);
    assert_eq!(request.to_raw()["query"]["term"]["status"]["value"], "paid");
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn query_helpers_filter_sort_and_project_real_documents() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::new(&std::env::var("SIGMIE_TEST_ELASTICSEARCH")?, Engine::Elasticsearch)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-query-helpers-{nonce}");
    let props = Properties::new([
        Field::new("category", "keyword"),
        Field::new("sku", "keyword"),
        Field::new("tag", "keyword"),
        Field::new("name", "text"),
        Field::new("stock", "integer"),
    ]);
    let body = Analysis::default().index_body(&props, 1, 0);
    client.put_index(&index, &body).await?;
    let work = async {
        let writes = [
            BulkOperation::upsert(
                "alpha",
                json!({"sku":"alpha-001","category":"books","tag":"featured","name":"Laravel Guide","stock":5}),
            ),
            BulkOperation::upsert(
                "beta",
                json!({"sku":"beta-002","category":"books","tag":"sale","name":"Elastic Search Handbook","stock":0}),
            ),
            BulkOperation::upsert(
                "gamma",
                json!({"sku":"gamma-003","category":"music","name":"Synth Album","stock":8}),
            ),
        ];
        let bulk = client.bulk(&index, &writes, Refresh::Immediate, false).await?;
        if bulk.failures().next().is_some() {
            return Err("bulk fixture write failed".into());
        }
        let mut results = Vec::new();
        for clause in [
            terms("category", &[json!("books")]),
            exists("tag"),
            ids(vec![json!("alpha"), json!("gamma")]),
            wildcard("sku", "beta-*"),
            regexp("sku", "gamma-00[0-9]"),
            fuzzy("name", "Laraval"),
        ] {
            let mut query = Request::new();
            query.query(clause).sort_by(&props, "sku:asc")?;
            results.push(
                query
                    .execute(&client, &index)
                    .await?
                    .hits()?
                    .into_iter()
                    .map(|h| h.document.id.unwrap())
                    .collect::<Vec<_>>(),
            );
        }
        let mut query = Request::new();
        query.parse_post_filter(&props, "category:'books'")?;
        query
            .parse(&props, "stock>=0")?
            .sort_by(&props, "stock:desc")?
            .set("_source", json!(["name"]));
        let rows = query.execute(&client, &index).await?.hits()?;
        let sources: Vec<Value> = rows.into_iter().map(|h| h.document.source).collect();
        Ok::<_, Box<dyn std::error::Error>>((results, sources))
    }
    .await;
    client.delete_index(&index).await?;
    let (results, sources) = work?;
    assert_eq!(
        results,
        [
            vec!["alpha", "beta"],
            vec!["alpha", "beta"],
            vec!["alpha", "gamma"],
            vec!["beta"],
            vec!["gamma"],
            vec!["alpha"]
        ]
    );
    assert_eq!(
        sources,
        [
            json!({"name":"Laravel Guide"}),
            json!({"name":"Elastic Search Handbook"})
        ]
    );
    Ok(())
}

#[test]
fn raw_query_keys_source_filters_and_inner_hits_survive_serialization() {
    use sigmie::engine::SourceFilter;
    use sigmie::search::aggregation::Aggregation;

    let props = Properties::from_raw(&json!({
        "0":{"type":"nested","properties":{"child":{"type":"keyword"}}},
        "reviews":{"type":"nested","properties":{"body":{"type":"text"}}},
        "age":{"type":"integer"}
    }));
    let reviews = nested("reviews", match_all());
    let mut request = Request::new();
    request
        .inner_hits(&props, &["reviews"], 2)
        .unwrap()
        .source(&SourceFilter {
            includes: vec!["title".into()],
            excludes: vec!["secret".into()],
        })
        .query(boolean(vec![reviews.clone()], vec![], vec![], vec![reviews.clone()]));
    let body = request.to_raw();
    assert_eq!(body["_source"], json!({"includes":["title"], "excludes":["secret"]}));
    let names = ["must", "filter"].map(|slot| {
        let options = &body["query"]["bool"][slot][0]["nested"]["inner_hits"];
        assert_eq!(
            options["_source"],
            json!({"includes":["reviews"],"excludes":["secret"]})
        );
        options["name"].as_str().unwrap()
    });
    assert_ne!(names[0], names[1]);
    let mut zero = Request::new();
    zero.inner_hits(&props, &["0"], 5)
        .unwrap()
        .query(must(vec![reviews, nested("0", match_all())]));
    let clauses = zero.to_raw()["query"]["bool"]["must"].clone();
    assert!(clauses[0]["nested"].get("inner_hits").is_none());
    assert_eq!(clauses[1]["nested"]["inner_hits"]["size"], 5);

    for input in [
        r#"{"0":"kept"}"#,
        r#"{"0":"a","1":"b"}"#,
        "{}",
        r#"{"term":{"0":{"value":"active"}}}"#,
        r#"{"match_all":{}}"#,
        r#"{"script":{"source":"return 1","params":{}}}"#,
        r#"{"term":{"status":"active"}}"#,
    ] {
        let clause = raw(input).unwrap();
        assert_eq!(must(vec![clause.clone()])["bool"]["must"], json!([clause]));
        assert_eq!(clause, serde_json::from_str::<Value>(input).unwrap());
    }
    let aggs =
        json!({"0":Aggregation::field("max","brand").to_raw(),"revenue":Aggregation::field("avg","amount").to_raw()});
    request
        .set("0", json!("kept"))
        .set("1", json!("also"))
        .set("aggs", aggs);
    let mut b = boolean(vec![], vec![], vec![], vec![term("price", 12.5)]);
    b["bool"]["1"] = json!("kept");
    b["bool"]["minimum_should_match"] = json!(1);
    let body = request.query(b).multi_search_request("0");
    assert_eq!(body.header["index"], "0");
    assert_eq!(body.body["query"]["bool"]["filter"][0]["term"]["price"]["value"], 12.5);
    assert_eq!(body.body["query"]["bool"]["1"], "kept");
    assert_eq!(body.body["query"]["bool"]["minimum_should_match"], 1);
    assert_eq!(body.body["0"], "kept");
    assert_eq!(body.body["1"], "also");
    assert_eq!(
        body.body["aggs"],
        json!({"0":{"max":{"field":"brand"}},"revenue":{"avg":{"field":"amount"}}})
    );

    let mut base = Request::new();
    base.set("sort", json!([{"price":"asc"}]));
    let mut first = base.clone();
    first
        .query(term("status", "paid"))
        .set("size", json!(3))
        .set("aggs", json!({"total":{"sum":{"field":"price"}}}));
    base.query(term("status", "open"));
    assert_eq!(base.to_raw()["size"], 500);
    assert!(!base.to_raw().as_object().unwrap().contains_key("aggs"));
    assert_eq!(base.to_raw()["sort"], first.to_raw()["sort"]);
    assert_eq!(base.multi_search_request("orders").body, base.to_raw());
    assert_eq!(first.to_raw()["query"]["term"]["status"]["value"], "paid");
    let parsed = sigmie::search::parse_filter(&props, "age<21")
        .unwrap()
        .strict()
        .unwrap();
    let nested = must(vec![must(vec![parsed])]);
    assert!(nested.to_string().contains(r#""lt":"21""#));
}

#[test]
fn term_lists_geo_collisions_and_completion_prefixes_retain_their_values() {
    let values = [json!("a")];
    let lookup = terms_lookup("brand", "catalog", "one", "brand");
    assert_eq!(
        lookup["terms"]["brand"],
        json!({"index":"catalog","id":"one","path":"brand"})
    );
    assert_eq!(terms("brand", &values)["terms"]["brand"], json!(["a"]));
    assert_eq!(ids(vec![json!("one")])["ids"]["values"], json!(["one"]));
    assert_eq!(
        multi_match(&["brand"], "a", None, None, None)["multi_match"]["fields"],
        json!(["brand"])
    );
    for field in ["distance", "boost"] {
        let clause = boosted(geo_distance(field, "10km", json!("51.49"), json!("13.77")), 4.).unwrap();
        let body = &clause["geo_distance"];
        assert_eq!(body["distance"], "10km");
        assert_eq!(body["boost"], 4.);
        assert_eq!(body[format!("{field}.lat")], "51.49");
        assert_eq!(body[format!("{field}.lon")], "13.77");
    }
    let histogram = sigmie::search::aggregation::Aggregation::date_histogram(
        "published",
        sigmie::search::aggregation::Interval::Fixed("1ms"),
    )
    .option("extended_bounds", json!({"min":i64::MIN}))
    .to_raw();
    assert_eq!(
        histogram["date_histogram"]["extended_bounds"]["min"].as_i64(),
        Some(i64::MIN)
    );
    let m = match_query("title", "red shoes", None, Some("and"), None);
    assert_eq!(
        m,
        json!({"match":{"title":{"query":"red shoes","boost":1,"operator":"and"}}})
    );
    let completion = |analyzer: &str, prefix| {
        Suggester::Completion {
            analyzer: Some(analyzer.into()),
            fuzzy: None,
        }
        .build("title", 5, prefix)
    };
    for analyzer in ["folding", "0"] {
        let single = suggest(None, [("complete".into(), completion(analyzer, None))]);
        assert_eq!(single["complete"]["completion"]["analyzer"], analyzer);
        assert_eq!(single["complete"]["prefix"], "");
    }
    for text in ["sta", "star"] {
        let body = suggest(
            Some(text),
            [
                ("text".into(), completion("0", None)),
                ("explicit".into(), completion("0", Some(""))),
            ],
        );
        assert_eq!(body["text"]["prefix"], text);
        assert_eq!(body["explicit"]["prefix"], "");
    }
    let term_suggest = |text| {
        Suggester::Term {
            mode: "always".into(),
            sort: "score".into(),
        }
        .build("title", 5, Some(text))
    };
    let phrase = Suggester::Phrase {
        gram_size: None,
        highlight: None,
    }
    .build("title", 5, Some("0"));
    let body = suggest(
        Some("0"),
        [
            ("0".into(), term_suggest("hi")),
            ("typos".into(), term_suggest("0")),
            ("phrase".into(), phrase),
        ],
    );
    assert_eq!(body["0"]["term"]["field"], "title");
    assert_eq!(body["0"]["text"], "hi");
    assert_eq!(body["typos"]["text"], "0");
    assert_eq!(body["phrase"]["text"], "0");
    assert_eq!(body["text"], "0");
    assert_eq!(term("0", "x")["term"]["0"]["value"], "x");
    assert_eq!(match_query("0", "x", None, None, None)["match"]["0"]["query"], "x");
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn low_level_query_contracts_on_elasticsearch() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::engine::SourceFilter;
    let client = Client::new(&std::env::var("SIGMIE_TEST_ELASTICSEARCH")?, Engine::Elasticsearch)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let first = format!("sigmie-query-{nonce}");
    let second = format!("{first}-other");
    let props = Properties::new([
        Field::new("status", "keyword"),
        Field::new("sku", "keyword"),
        Field::new("title", "text"),
        Field::new("rank", "long"),
        Field::new("price", "double"),
    ]);
    let definition = Analysis::default().index_body(&props, 1, 0);
    client.put_index(&first, &definition).await?;
    let work = async {
        client.put_index(&second, &definition).await?;
        let rows = [
            BulkOperation::upsert(
                "one",
                json!({"status":"published","sku":"book-001","rank":1,"price":1.2,"title":"quick brown fox"}),
            ),
            BulkOperation::upsert(
                "two",
                json!({"status":"published","sku":"book-002","rank":2,"price":1.8,"title":"quick agile brown fox"}),
            ),
            BulkOperation::upsert(
                "missing",
                json!({"status":"draft","sku":"video-003","rank":null,"title":"other material"}),
            ),
            BulkOperation::upsert(
                "maximum",
                json!({"status":"draft","sku":"video-004","rank":i64::MAX,"title":"Nico Orfanos"}),
            ),
        ];
        for (index, docs) in [(&first, rows.as_slice()), (&second, &rows[..1])] {
            let response = client.bulk(index, docs, Refresh::Immediate, false).await?;
            if response.failures().next().is_some() {
                return Err("fixture indexing failed".into());
            }
        }
        let sorted_ids = |response: sigmie::engine::SearchResponse| -> Result<Vec<String>, sigmie::engine::Error> {
            let mut ids = response
                .hits()?
                .into_iter()
                .map(|hit| hit.document.id.unwrap())
                .collect::<Vec<_>>();
            ids.sort();
            Ok(ids)
        };
        let matching = boolean(
            vec![
                regexp("sku", "book-00[0-9]"),
                match_query("title", "fox", None, None, None),
            ],
            vec![],
            vec![wildcard("sku", "video-*")],
            vec![term("status", "published"), range("rank", [(">", json!(1))])],
        );
        let combined = boolean(
            vec![
                term("status", "published"),
                exists("sku"),
                terms("status", &[json!("published")]),
            ],
            vec![must(vec![text("match", "title", "quick", None)])],
            vec![ids(vec![json!("none")]), wildcard("sku", "video-*")],
            vec![
                match_all(),
                fuzzy("status", "published"),
                multi_match(&["title"], "fox", None, None, None),
            ],
        );
        let mut results = Vec::new();
        for clause in [
            matching,
            combined,
            boolean(vec![match_all()], vec![], vec![], vec![match_none()]),
            text("match_phrase", "title", "quick brown", None),
            match_query("title", "Nico Orfanos", None, None, None),
            match_query("title", "Nico Orfanos", Some("keyword"), None, None),
            range("rank", [(">=", json!(i64::MAX))]),
            range("rank", [("<=", json!(2))]),
            multi_match(&["title"], "fox", None, None, None),
            match_none(),
        ] {
            results.push(sorted_ids(
                Request::new().query(clause).execute(&client, &first).await?,
            )?);
        }
        let mut parsed = Request::new();
        let expression = "status:'published' AND rank<2";
        if parsed.parse(&Properties::default(), expression).is_ok() {
            return Err("unknown fields accepted".into());
        }
        let parsed_ids = sorted_ids(parsed.parse(&props, expression)?.execute(&client, &first).await?)?;
        let nested_ids = sorted_ids(
            Request::new()
                .query(must(vec![parsed.to_raw()["query"].clone()]))
                .execute(&client, &first)
                .await?,
        )?;
        let base = term("status", "published");
        let filtered_ids = sorted_ids(
            Request::new()
                .post_filter(base.clone())
                .execute(&client, &first)
                .await?,
        )?;
        let object_ids = sorted_ids(Request::new().query(base.clone()).execute(&client, &first).await?)?;
        let mut q = Request::new();
        q.query(base).sort_by(&props, "rank:desc")?;
        let docs = q.execute(&client, &first).await?.hits()?;
        q.source(&SourceFilter {
            includes: vec!["title".into()],
            ..Default::default()
        });
        let projected = q.execute(&client, &first).await?.hits()?;
        let mut lazy = q.lazy(&client, &first, 1).await?;
        let mut paged = Vec::new();
        while let Some(hit) = lazy.next_hit().await? {
            paged.push(hit.document.id.unwrap());
        }
        let mut visited = Vec::new();
        q.set("sort", json!({"rank":"desc"}))
            .each(&client, &first, 1, |hit| visited.push(hit.document.id.unwrap()))
            .await?;
        let both = format!("{first},{second}");
        let mut natural = Request::new();
        natural.query(raw(r#"{"match":{"title":"quick"}}"#)?);
        let once = sorted_ids(natural.execute(&client, &first).await?)?;
        let twice = sorted_ids(natural.execute(&client, &both).await?)?;
        let empty = Request::new()
            .query(match_none())
            .set("aggs", json!({}))
            .execute(&client, &first)
            .await?
            .hits()?;

        let mut groups = Vec::new();
        for (field, sort, filter) in [
            ("rank", json!(["rank"]), ids(vec![json!("missing"), json!("maximum")])),
            (
                "price",
                json!([{"price":{"numeric_type":"long"}}]),
                term("status", "published"),
            ),
        ] {
            let mut q = Request::new();
            q.query(filter)
                .set("collapse", json!({"field":field}))
                .set("sort", sort);
            let mut found = Vec::new();
            q.each(&client, &first, 1, |hit| found.push(hit.document.id.unwrap()))
                .await?;
            found.sort();
            groups.push(found);
        }
        let mut zero = sigmie::search::Search::new(&props);
        let zero = zero.query("0").execute(&client, &first).await?;
        if !zero["hits"].is_array() {
            return Err("zero search response has no hit list".into());
        }
        let script = function_score(match_all(), "params.x / 2", json!({"x":1.0}), "replace");
        let mut scoring = Request::new();
        scoring.query(script);
        let search = scoring.execute(&client, &first).await?;
        let batch = client.multi_search(&[scoring.multi_search_request(&first)]).await?;
        if batch[0].raw()["hits"]["hits"][0]["_score"] != 0.5 || search.raw()["hits"]["hits"][0]["_score"] != 0.5 {
            return Err("script lost fractional division".into());
        }
        Ok::<_, Box<dyn std::error::Error>>((
            results,
            parsed_ids,
            nested_ids,
            filtered_ids,
            object_ids,
            docs,
            projected,
            paged,
            visited,
            once,
            twice,
            empty,
            groups,
        ))
    }
    .await;
    client.delete_index(&second).await?;
    client.delete_index(&first).await?;
    let (results, parsed, nested, filtered, object, docs, projected, paged, visited, once, twice, empty, groups) =
        work?;
    assert_eq!(
        results,
        [
            vec!["two"],
            vec!["one", "two"],
            vec![],
            vec!["one"],
            vec!["maximum"],
            vec![],
            vec!["maximum"],
            vec!["one", "two"],
            vec!["one", "two"],
            vec![]
        ]
    );
    assert_eq!(parsed, ["one"]);
    assert_eq!(nested, parsed);
    assert_eq!(filtered, ["one", "two"]);
    assert_eq!(object, filtered);
    assert_eq!(
        docs.iter()
            .map(|h| h.document.id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        ["two", "one"]
    );
    assert_eq!(docs[0].document.source["sku"], "book-002");
    assert_eq!(projected[0].document.source, json!({"title":"quick agile brown fox"}));
    assert_eq!(paged, ["two", "one"]);
    assert_eq!(visited, paged);
    assert_eq!(once, ["one", "two"]);
    assert_eq!(twice, ["one", "one", "two"]);
    assert!(empty.is_empty());
    assert_eq!(groups, [vec!["maximum", "missing"], vec!["one", "two"]]);
    Ok(())
}

#[test]
fn utility_query_payloads_keep_aggregation_labels_and_suggestion_options() {
    use sigmie::search::{
        aggregation::Aggregation,
        query::{Suggester, must, raw, suggest},
    };

    let metric = Aggregation::field("avg", "price").meta("label", json!("Average price"));
    let pipeline = Aggregation::pipeline("avg_bucket", json!("prices>price")).meta("label", json!("Average bucket"));
    assert_eq!(
        metric.to_raw(),
        json!({"avg":{"field":"price"},"meta":{"label":"Average price"}})
    );
    assert_eq!(
        pipeline.to_raw(),
        json!({"avg_bucket":{"buckets_path":"prices>price"},"meta":{"label":"Average bucket"}})
    );
    let term = raw(r#"{"term":{"status":"active"}}"#).unwrap();
    assert_eq!(must(vec![term])["bool"]["must"], json!([{"term":{"status":"active"}}]));

    let completion = Suggester::Completion {
        analyzer: Some("autocomplete_analyzer".into()),
        fuzzy: Some((4, 2)),
    }
    .build("title_suggest", 5, Some("sig"));
    let term = Suggester::Term {
        mode: "missing".into(),
        sort: "score".into(),
    }
    .build("title", 5, None);
    let phrase = Suggester::Phrase {
        gram_size: None,
        highlight: None,
    }
    .build("title", 5, None);
    let suggestion = suggest(
        Some("sigmie"),
        [
            ("title_completion".into(), completion),
            ("title_term".into(), term),
            ("title_phrase".into(), phrase),
        ],
    );
    assert_eq!(suggestion["text"], "sigmie");
    assert_eq!(suggestion["title_term"]["term"]["field"], "title");
    assert_eq!(suggestion["title_phrase"]["phrase"]["field"], "title");
    assert_eq!(suggestion["title_completion"]["prefix"], "sig");
    assert_eq!(
        suggestion["title_completion"]["completion"]["analyzer"],
        "autocomplete_analyzer"
    );
    assert_eq!(
        suggestion["title_completion"]["completion"]["fuzzy"],
        json!({"fuzziness":"AUTO","prefix_length":2,"min_length":4,"unicode_aware":true})
    );

    let properties = Properties::new([Field::new("title", "title")]);
    let mut search = sigmie::search::Search::new(&properties);
    search.typo_fields = vec!["title".into()];
    search.query("sigmie");
    let request = search.make_search().unwrap();
    let input = &request["query"]["bool"]["must"][1]["bool"]["should"][0];
    let clauses = input["bool"]["should"][0]["function_score"]["query"]["bool"]["should"]
        .as_array()
        .unwrap();
    let expected = json!({"match_bool_prefix":{"title":{
        "analyzer":"title_field_analyzer","boost":1,"fuzziness":"AUTO:3,6",
        "fuzzy_transpositions":true,"prefix_length":0,"query":"sigmie"
    }}});
    assert!(clauses.contains(&expected), "{request}");
}

#[test]
fn raw_query_sections_preserve_named_fields_and_filtered_vector_lists() {
    let clause = json!({"field":"embedding","query_vector":[0.5,0.5],"k":1,"num_candidates":10});
    let filtered: Vec<_> = [None, None, Some(&clause)].into_iter().flatten().collect();
    let mut request = Request::new();
    assert_eq!(request.set("knn", json!(filtered)).to_raw()["knn"], json!([clause]));
    assert_eq!(request.set("knn", clause.clone()).to_raw()["knn"], clause);
    for (name, field) in [
        ("script_fields", json!({"script":{"source":"return 1"}})),
        ("runtime_mappings", json!({"type":"long"})),
    ] {
        assert_eq!(request.set(name, json!([])).to_raw()[name], json!({}));
        assert_eq!(
            request.set(name, json!([field])).multi_search_request("orders").body[name],
            json!({"0":field})
        );
    }
    assert_eq!(
        request
            .sort([json!({"price":[]})])
            .multi_search_request("products")
            .body["sort"],
        json!([{"price":{}}])
    );
    let props = Properties::new([Field::new("pin", "geo_point")]);
    let sorted = sigmie::search::parse_sort(&props, "pin[1e-6,-2e-5]:m:asc")
        .strict()
        .unwrap();
    assert_eq!(sorted[0]["_geo_distance"]["pin"], json!({"lat":1e-6,"lon":-2e-5}));
    let filtered = sigmie::search::parse_filter(&props, "pin:1e2m[1e-6,-2e-5]")
        .unwrap()
        .strict()
        .unwrap();
    let distance = &filtered["bool"]["must"][0]["geo_distance"];
    assert_eq!(distance["distance"], "1e2m");
    for (name, expected) in [("lat", 1e-6), ("lon", -2e-5)] {
        let v = &distance["pin"][name];
        assert_eq!(v.as_f64().or_else(|| v.as_str()?.parse().ok()), Some(expected));
    }
}
