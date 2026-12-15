use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};
use sigmie::{
    SigmieIndex,
    ai::{IndexTool, IndexTools},
    engine::{BulkOperation, Client, Engine, Error, Refresh},
    search::{Field, Properties},
};

fn offline(name: &str, fields: Properties) -> SigmieIndex {
    let client = Client::new("http://127.0.0.1:1", Engine::Elasticsearch).unwrap();
    SigmieIndex::new(client, name, fields).unwrap()
}

#[tokio::test]
async fn schema_matches_the_php_oracle_and_each_tool_has_strict_json_arguments() {
    let properties = Properties::new([
        Field::new("title", "text"),
        Field::new("brand", "keyword"),
        Field::new("price", "price"),
        Field::new("secret", "keyword"),
        Field::container(
            "sections",
            "nested",
            Properties::new([
                Field::new("kind", "keyword"),
                Field::new("body", "text"),
                Field::new("note", "keyword"),
            ]),
        ),
        Field::container(
            "orders",
            "nested",
            Properties::new([Field::container(
                "items",
                "nested",
                Properties::new([
                    Field::new("sku", "keyword"),
                    Field::container("details", "object", Properties::new([Field::new("color", "keyword")])),
                ]),
            )]),
        ),
    ]);
    let index = offline("products", properties);
    let tools = index
        .tools()
        .with_private_fields(["secret", "sections.note"])
        .with_field_description("title", "Public product title")
        .with_field_description("sections.note", "Internal annotation");
    let expected: Value = serde_json::from_str(include_str!("../parity/ai/index-schema.json")).unwrap();
    assert_eq!(tools.result(IndexTool::Describe, &json!({})).await.unwrap(), expected);
    let description = tools.description(IndexTool::Search);
    for line in [
        "- title [text]: query only — Public product title",
        "- secret [keyword] (filter only):",
        "- note [keyword] (filter only):",
        "discover_filter_values_products",
        "describe_index_products",
        "name:desc",
        "orders:{items:{sku:'value' AND details.color:'value'}}",
        "- details.color [keyword]",
    ] {
        assert!(description.contains(line), "missing {line}");
    }
    for tool in IndexTool::ALL {
        let definition = tools.definition(tool);
        let schema = &definition["parameters"];
        assert_eq!(definition["name"], tools.name(tool));
        assert_eq!(schema["additionalProperties"], false);
        assert!(
            schema["properties"]
                .as_object()
                .unwrap()
                .keys()
                .all(|key| { schema["required"].as_array().unwrap().contains(&json!(key)) })
        );
    }
    assert_eq!(
        tools
            .definitions()
            .map(|definition| definition["name"].clone())
            .collect::<Vec<_>>(),
        IndexTool::ALL.map(|tool| json!(tools.name(tool))),
    );
    let schema = tools.schema(IndexTool::Search);
    assert_eq!(schema["properties"]["query"]["type"], "string");
    assert_eq!(schema["properties"]["page"]["minimum"], 1);
    assert_eq!(schema["properties"]["per_page"]["minimum"], 0);
    assert_eq!(schema["properties"]["matches"]["type"], json!(["string", "null"]));
    assert_eq!(
        tools.schema(IndexTool::GetDocuments)["properties"]["ids"]["maxItems"],
        100
    );
    assert_eq!(
        tools.schema(IndexTool::SampleDocuments)["properties"]["limit"]["maximum"],
        20
    );
    assert_eq!(
        tools.schema(IndexTool::FilterValues)["properties"]["limit"]["maximum"],
        i32::MAX
    );
}

#[tokio::test]
async fn schema_reflects_restored_capabilities_and_skips_disabled_mappings() {
    let index = offline(
        "products",
        Properties::from_raw(&json!({
            "disabled":{"type":"object","enabled":false,"properties":{"ghost":{"type":"keyword"}}},
            "label with spaces":{"type":"text","fields":{"keyword":{"type":"keyword"}}},
            "order":{"type":"object","properties":{"id":{"type":"keyword","meta":{"type":"identifier"}}}},
            "metadata":{"type":"flattened"},
            "sku":{"type":"keyword","index":false,"doc_values":false},
            "shipped":{"type":"date","format":"dd/MM/yyyy"},
            "paid":{"type":"date","format":"epoch_second"},
            "window":{"type":"date_range"},
            "sections":{"type":"nested","properties":{"body":{"type":"text"},"vector":{"type":"dense_vector"}}}
        })),
    );
    let fields = IndexTools::new(&index)
        .result(IndexTool::Describe, &json!({}))
        .await
        .unwrap();
    let field = |name| {
        fields["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|field| field["name"] == name)
            .unwrap()
    };
    assert_eq!(field("label with spaces")["filter"], "query only");
    assert_eq!(field("label with spaces")["facetable"], false);
    assert_eq!(field("order.id")["filter"], "order.id:42 order.id:[1,2] order.id>10");
    assert_eq!(field("sku")["filterable"], false);
    assert_eq!(field("sku")["sortable"], false);
    assert_eq!(field("shipped")["filter"], "shipped>'01/01/2024' shipped<'31/12/2024'");
    assert_eq!(field("paid")["filter"], "paid>'1704067200' paid<'1735603200'");
    assert_eq!(field("window")["filter"], "window>'2024-01-01'");
    assert_eq!(field("metadata")["type"], "flat_object");
    assert_eq!(field("sections")["filter"], "sections:*");
    assert_eq!(field("sections")["subfields"].as_array().unwrap().len(), 1);
    assert!(!fields.to_string().contains("ghost"));
}

#[test]
fn long_tool_names_use_a_stable_hash_of_the_entire_index_name() {
    let first = offline(&format!("{}a", "product".repeat(12)), Properties::default());
    let second = offline(&format!("{}b", "product".repeat(12)), Properties::default());
    let dotted = offline("product.read", Properties::default());
    for operation in IndexTool::ALL {
        let names = [&first, &second, &dotted].map(|index| IndexTools::new(index).name(operation));
        assert_ne!(names[0], names[1]);
        for name in names {
            assert!(name.len() <= 64 && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'));
        }
    }
}

#[tokio::test]
async fn tools_validate_requests_and_guards_before_engine_access() {
    let index = offline(
        "products",
        Properties::new([
            Field::new("tenant", "keyword"),
            Field::new("brand", "keyword"),
            Field::new("location", "geo_point"),
            Field::container("sections", "nested", Properties::new([Field::new("ip", "keyword")])),
        ]),
    );
    assert!(matches!(
        IndexTools::new(&index).with_base_filters("missing:'server-secret'"),
        Err(Error::Validation(_))
    ));
    let tools = IndexTools::new(&index)
        .with_base_filters("tenant:'private-scope'")
        .unwrap()
        .with_private_fields(["tenant", "location", "sections.ip"]);
    for (tool, args, expected) in [
        (IndexTool::Search, json!({"filters":") OR brand:'b'"}), "filter"),
        (IndexTool::Search, json!({"filters":"unknown:'b'"}), "unknown"),
        (IndexTool::Search, json!({"sort":"brand asc"}), "colon"),
        (IndexTool::Search, json!({"facets":"missing"}), "missing"),
        (IndexTool::Search, json!({"facet_filters":"missing:'b'"}), "missing"),
        (
            IndexTool::Search,
            json!({"sort":"tenant:asc"}),
            "Field tenant is private",
        ),
        (
            IndexTool::Search,
            json!({"sort":"brand:location[1,2]:km:asc"}),
            "Field location is private",
        ),
        (
            IndexTool::Search,
            json!({"facets":"brand sections.ip"}),
            "Field sections.ip is private",
        ),
        (
            IndexTool::Search,
            json!({"matches":"sections:101"}),
            "Invalid matches entry",
        ),
        (
            IndexTool::Search,
            json!({"matches":"sections.ip"}),
            "Field sections.ip is private",
        ),
        (
            IndexTool::Search,
            json!({"page":2147483647,"per_page":2147483647}),
            "offset",
        ),
        (
            IndexTool::FilterValues,
            json!({"field":"tenant","limit":0}),
            "Field tenant is private",
        ),
        (
            IndexTool::FilterValues,
            json!({"field":"brand:5","limit":0}),
            "does not exist",
        ),
        (
            IndexTool::FilterValues,
            json!({"field":"brand","limit":0,"filters":"missing:'b'"}),
            "missing",
        ),
    ] {
        assert!(
            matches!(tools.result(tool, &args).await, Err(Error::Validation(_))),
            "{args}"
        );
        let handled = tools.handle(tool, &args).await;
        assert!(handled["error"].as_str().unwrap().contains(expected), "{handled}");
        assert!(!handled.to_string().contains("private-scope"));
    }
    assert_eq!(
        tools
            .result(IndexTool::FilterValues, &json!({"field":"brand","limit":0}))
            .await
            .unwrap(),
        json!({"field":"brand","values":[],"truncated":false,"other_documents":0})
    );
    assert_eq!(
        tools
            .result(IndexTool::GetDocuments, &json!({"ids":[null,"",false]}))
            .await
            .unwrap(),
        json!([])
    );
}

#[tokio::test]
async fn private_tool_listings_reject_each_upstream_dataset_without_echoing_values() {
    let index = offline(
        "contacts",
        Properties::new([
            Field::new("region", "keyword"),
            Field::new("secret", "keyword"),
            Field::container("contacts", "nested", Properties::new([Field::new("email", "keyword")])),
        ]),
    );
    let tools = IndexTools::new(&index).with_private_fields(["contacts.email", "secret"]);
    for (tool, args, field) in [
        (
            IndexTool::FilterValues,
            json!({"field":"contacts.email"}),
            "contacts.email",
        ),
        (
            IndexTool::FilterValues,
            json!({"field":"contacts.email","filters":"contacts:{email:'jane@example.com'}"}),
            "contacts.email",
        ),
        (IndexTool::FilterValues, json!({"field":"secret"}), "secret"),
        (
            IndexTool::Search,
            json!({"query":"","facets":"region contacts.email:10"}),
            "contacts.email",
        ),
        (
            IndexTool::Search,
            json!({"query":"","facets":"contacts.email","facet_filters":"contacts.email:'jane@example.com'"}),
            "contacts.email",
        ),
        (IndexTool::Search, json!({"query":"","sort":"secret:asc"}), "secret"),
    ] {
        let response = tools.handle(tool, &args).await;
        assert!(
            response["error"].as_str().unwrap().contains(&format!(
                "Field {field} is private and cannot be listed, grouped, faceted or sorted; you can still filter on it."
            )),
            "{response}"
        );
        for secret in [
            "SECRET-VALUE",
            "OTHER-SECRET",
            "jane@example.com",
            "john@example.com",
            "max@example.com",
        ] {
            assert!(!response.to_string().contains(secret));
        }
    }
}

fn scripted(replies: Vec<Value>, properties: Properties) -> (SigmieIndex, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        &format!("http://{}", listener.local_addr().unwrap()),
        Engine::Elasticsearch,
    )
    .unwrap();
    let server = thread::spawn(move || {
        replies.into_iter().map(|reply| {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut first = String::new();
            reader.read_line(&mut first).unwrap();
            assert!(first.starts_with("POST /products/_search "));
            let length = loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                assert!(!header.is_empty());
                if let Some(size) = header.strip_prefix("content-length: ") {
                    break size.trim().parse::<usize>().unwrap();
                }
            };
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" { break; }
            }
            let mut request = vec![0; length];
            reader.read_exact(&mut request).unwrap();
            let payload = reply.to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
            serde_json::from_slice(&request).unwrap()
        }).collect()
    });
    (SigmieIndex::new(client, "products", properties).unwrap(), server)
}

#[tokio::test]
async fn discovery_keeps_zero_keys_and_reads_omitted_counts_at_the_bucket() {
    let nested = "orders.items.sku";
    let special = "sum_other_doc_count";
    let properties = Properties::from_raw(&json!({
        "orders":{"type":"nested","properties":{"items":{"type":"nested","properties":{"sku":{"type":"keyword"}}}}},
        (special):{"type":"keyword"}
    }));
    let (index, server) = scripted(
        vec![
            json!({"aggregations":{(nested):{"_nested":{"_nested":{(nested):{(nested):{
                "buckets":[{"key":"0","doc_count":5,"_documents":{"doc_count":3}}],
                "sum_other_doc_count":2
            }}}}}}}),
            json!({"aggregations":{(special):{(special):{
                "buckets":[{"key":"0","doc_count":3}], "sum_other_doc_count":4
            }}}}),
        ],
        properties,
    );
    let tools = IndexTools::new(&index);
    for (field, other) in [(nested, 2), (special, 4)] {
        assert_eq!(
            tools
                .result(IndexTool::FilterValues, &json!({"field":field,"limit":1}))
                .await
                .unwrap(),
            json!({"field":field,"values":{"0":3},"truncated":true,"other_documents":other})
        );
    }
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn tool_response_errors_do_not_echo_the_server_scope() {
    let properties = Properties::from_raw(&json!({"tenant":{"type":"keyword"}}));
    let (index, server) = scripted(
        vec![
            json!({"timed_out":true}),
            json!({"error":{"root_cause":[{"reason":"tenant:'server-secret' at [Source: request body]"}]},"status":400}),
        ],
        properties,
    );
    let tools = IndexTools::new(&index)
        .with_base_filters("tenant:'server-secret'")
        .unwrap();
    let timeout = tools.handle(IndexTool::Search, &json!({"query":""})).await;
    assert!(timeout["error"].as_str().unwrap().contains("timed out"));
    let error = tools.handle(IndexTool::Search, &json!({"query":""})).await;
    assert!(
        error["error"]
            .as_str()
            .unwrap()
            .contains("Elasticsearch could not complete the search")
    );
    assert!(!error.to_string().contains("server-secret"));
    assert_eq!(server.join().unwrap().len(), 2);
}

#[tokio::test]
async fn unscoped_tool_errors_report_cluster_reasons_as_valid_json() {
    // AiApisTest::an_elasticsearch_reason_is_the_tool_error
    // AiApisTest::test_string_cluster_error_returns_its_reason
    // AiApisTest::a_tool_error_with_invalid_utf8_is_json
    let invalid_bytes = [b'b', b'a', b'd', b' ', 0xb1];
    let (index, server) = scripted(
        vec![
            json!({"error":{"root_cause":[{"type":"parsing_exception","reason":"0 at [Source: encoded body]"}],"reason":"alternative"},"status":400}),
            json!({"error":"Index is closed","status":400}),
            json!({"error":String::from_utf8_lossy(&invalid_bytes),"status":400}),
        ],
        Properties::default(),
    );
    let tools = index.tools();
    for reason in ["0", "Index is closed", "bad �"] {
        let response = tools.handle(IndexTool::Search, &json!({"query":""})).await;
        assert_eq!(
            response["error"],
            format!(
                "{reason} Check the field names and the filter/sort syntax in this tool's description, then try again."
            )
        );
        assert!(serde_json::from_str::<Value>(&response.to_string()).is_ok());
    }
    assert_eq!(server.join().unwrap().len(), 3);
}

#[tokio::test]
async fn forged_hit_metadata_and_nested_private_values_are_removed_from_responses() {
    let properties = Properties::from_raw(&json!({
        "title":{"type":"text"},
        "sections-list":{"type":"nested","properties":{"topic":{"type":"keyword"},"private":{"type":"keyword"}}}
    }));
    let (index, server) = scripted(
        vec![json!({"hits":{"total":{"value":1},"hits":[{
            "_id":"actual", "_source":{"_id":"fake","_matches":{"fake":{}},"1":"kept","2":"also","0":"zero","title":"Title",
                "sections-list":[{"topic":"public","private":"hidden"}], "sections-list.private":"hidden"},
            "inner_hits":{"sections-list#1":{"hits":{"total":{"value":1},"hits":[{
                "_nested":{"field":"sections-list","offset":0},"_source":{"topic":"public","private":"hidden"},
            }]}}}
        }]}})],
        properties,
    );
    let response = IndexTools::new(&index)
        .with_private_fields(["sections-list.private"])
        .result(
            IndexTool::Search,
            &json!({"filters":"sections-list:{topic:'public'}","matches":"sections-list:1"}),
        )
        .await
        .unwrap();
    assert_eq!(
        response["hits"][0],
        json!({
            "_id":"actual", "1":"kept","2":"also","0":"zero", "title":"Title", "sections-list":[{"topic":"public"}],
            "_matches":{"sections-list":{"total":1,"items":[{"_offset":0,"topic":"public"}]}}
        })
    );
    let [body] = server.join().unwrap().try_into().unwrap();
    let body: Value = body;
    assert_eq!(
        body["_source"]["excludes"],
        json!(["_embeddings", "sections-list.private"])
    );
}

#[tokio::test]
async fn schema_describes_the_nested_filter_group_for_flattened_children() {
    let index = offline(
        "orders",
        Properties::from_raw(&json!({
            "orders":{"type":"nested","properties":{
                "id":{"type":"keyword"},
                "customer":{"type":"object","properties":{"city":{"type":"keyword"}}}
            }}
        })),
    );
    let schema = index.tools().result(IndexTool::Describe, &json!({})).await.unwrap();
    let orders = &schema["fields"][0];
    assert_eq!(orders["name"], "orders");
    assert_eq!(orders["filterable"], true);
    assert_eq!(orders["sortable"], false);
    assert_eq!(orders["facetable"], false);
    assert_eq!(orders["filter"], "orders:{id:'value' AND customer.city:'value'}");
}

#[tokio::test]
async fn request_defaults_keep_numeric_sort_fields_and_the_price_histogram_interval() {
    let properties = Properties::new([
        Field::new("0", "keyword"),
        Field::new("1", "keyword"),
        Field::new("price", "price"),
        Field::new("brand", "keyword"),
    ]);
    let (index, server) = scripted(vec![json!({}); 6], properties);
    let tools = IndexTools::new(&index);
    for args in [
        json!({"query":"","sort":0,"facets":"0"}),
        json!({"query":"","sort":1,"facets":false}),
        json!({"query":"","sort":{"brand":"asc"},"page":3,"per_page":2}),
    ] {
        tools.result(IndexTool::Search, &args).await.unwrap();
    }
    for args in [
        json!({"field":"price","limit":5}),
        json!({"field":"price","limit":null}),
        json!({"field":"brand","limit":5}),
    ] {
        tools.result(IndexTool::FilterValues, &args).await.unwrap();
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[0]["sort"][0]["0"], "asc");
    assert_eq!(requests[0]["aggs"]["0"]["aggs"]["0"]["terms"]["size"], 10);
    assert_eq!(requests[1]["sort"][0]["1"], "asc");
    assert!(requests[1]["aggs"].get("0").is_none());
    assert_eq!(requests[2]["sort"], json!(["_score"]));
    assert_eq!(requests[2]["from"], 4);
    assert_eq!(requests[2]["size"], 2);
    for request in &requests[3..5] {
        assert_eq!(
            request["aggs"]["price"]["aggs"]["price_histogram"]["histogram"]["interval"].as_f64(),
            Some(10.0)
        );
    }
    assert_eq!(requests[5]["aggs"]["brand"]["aggs"]["brand"]["terms"]["size"], 5);
}

#[tokio::test]
async fn custom_facet_formatter_keeps_numeric_keys_and_respects_the_tool_scope() {
    let properties = Properties::new([Field::new("code", "keyword"), Field::new("secret", "keyword")]);
    let response = json!({
        "hits":{"total":{"value":1},"hits":[{"_id":"7","_source":{
            "code":"0","secret":"withheld","_embeddings":{"note":"withheld"}
        }}]},
        "aggregations":{"code":{"code":{"buckets":[{"key":"0","doc_count":1}]}}}
    });
    let (index, server) = scripted(vec![response; 3], properties);
    let tools = IndexTools::new(&index)
        .with_private_fields(["secret"])
        .with_base_filters("secret:'scope-value'")
        .unwrap()
        .with_facet_formatter(|field, decoded| {
            assert_eq!(field, "code");
            assert_eq!(decoded, json!({"0":1}));
            json!([4, 3])
        });
    let args = json!({"field":"code"});
    assert_eq!(
        tools.result(IndexTool::FilterValues, &args).await.unwrap()["values"],
        json!([4, 3])
    );
    assert_eq!(
        tools.handle(IndexTool::FilterValues, &args).await["values"],
        json!({"0":4,"1":3})
    );
    let private = tools.handle(IndexTool::FilterValues, &json!({"field":"secret"})).await;
    assert!(private["error"].as_str().unwrap().contains("is private"));
    let search = tools
        .handle(
            IndexTool::Search,
            &json!({"facets":"code","fields":"code,secret,_embeddings"}),
        )
        .await;
    assert_eq!(search["hits"][0], json!({"_id":"7","code":"0"}));
    assert_eq!(search["facets"]["code"], json!([4, 3]));
    for request in server.join().unwrap() {
        assert!(request["query"].to_string().contains("scope-value"));
        assert_eq!(request["_source"]["excludes"], json!(["_embeddings", "secret"]));
    }
}

#[tokio::test]
async fn match_requests_accept_unicode_space_between_nested_paths() {
    let children = Properties::new([Field::new("kind", "keyword")]);
    let properties = Properties::new([
        Field::container("sections", "nested", children.clone()),
        Field::container("comments", "nested", children),
    ]);
    let (index, server) = scripted(vec![json!({"hits":{"total":{"value":0},"hits":[]}})], properties);
    IndexTools::new(&index)
        .result(
            IndexTool::Search,
            &json!({
                "filters":"sections:{kind:'intro'} AND comments:{kind:'public'}",
                "matches":"sections:2\u{00a0}comments:3"
            }),
        )
        .await
        .unwrap();
    let requests = server.join().unwrap();
    let query = requests[0]["query"].to_string();
    assert!(query.contains(r#""name":"sections#1""#), "{query}");
    assert!(query.contains(r#""name":"comments#2""#), "{query}");
}

#[tokio::test]
#[ignore = "requires disposable Elasticsearch and OpenSearch endpoints"]
async fn live_tool_suite_scopes_every_query_and_withholds_embeddings() -> Result<(), Error> {
    for (engine, endpoint) in [
        (Engine::Elasticsearch, "SIGMIE_TEST_ELASTICSEARCH"),
        (Engine::OpenSearch, "SIGMIE_TEST_OPENSEARCH"),
    ] {
        let client = Client::new(&std::env::var(endpoint).unwrap(), engine)?;
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let name = format!("sigmie-scoped-tools-{nonce}");
        let props = Properties::from_raw(&json!({
            "title":{"type":"text"}, "tenant":{"type":"keyword"}, "brand":{"type":"keyword"}, "created":{"type":"date"},
            "sections":{"type":"nested","properties":{"text":{"type":"text"},"kind":{"type":"keyword"}}}
        }));
        client
            .create_index(
                &name,
                &json!({"number_of_shards":1,"number_of_replicas":0}),
                &json!({"properties":props.to_raw()}),
            )
            .await?;
        let result = async {
            let documents = [
                ("a", "north", "Visible", "Solar plans", "Solar installation"),
                ("b", "north", "Visible", "Other plans", "Wind installation"),
                ("c", "south", "Outside", "Excluded solar plans", "Solar installation"),
            ]
            .map(|(id, tenant, brand, title, text)| BulkOperation::Index {
                id: Some(id.into()),
                source: json!({
                    "tenant":tenant, "brand":brand, "title":title, "created":"2024-01-02",
                    "sections":[{"text":"Introduction","kind":"intro"},{"text":text,"kind":"detail"}],
                    "_embeddings":{"title":{"embedding":[123.25,124.25]}}
                }),
            });
            client.bulk(&name, &documents, Refresh::WaitFor, false).await?;
            let index = SigmieIndex::new(client.clone(), &name, props)?;
            let tools = index
                .tools()
                .with_base_filters("tenant:'north'")?
                .with_private_fields(["tenant"]);
            let mut replies = Vec::new();
            for (tool, args) in [
                (IndexTool::Search, json!({"query":"solar","fields":"title,_embeddings"})),
                (IndexTool::Search, json!({"query":"solar","fields":"title,_embeddings","matches":"sections.text"})),
                (IndexTool::FilterValues, json!({"field":"brand"})),
                (IndexTool::SampleDocuments, json!({"limit":20,"fields":"title,_embeddings"})),
                (IndexTool::GetDocuments, json!({"ids":["a","c","b"],"fields":"title,_embeddings"})),
                (IndexTool::Describe, json!({})),
                (IndexTool::Analytics, json!({
                    "widget":"table","date_field":"created","from":"2024-01-01","to":"2024-01-04","fields":"title,_embeddings"
                })),
                (IndexTool::Analytics, json!({
                    "widget":"kpi","metric":"count","include_hits":1,"date_field":"created",
                    "from":"2024-01-01","to":"2024-01-04","hit_fields":"title,_embeddings"
                })),
            ] {
                replies.push(tools.result(tool, &args).await?);
            }
            Ok::<_, Error>(replies)
        }
        .await;
        client.delete_index(&name).await?;
        let [plain, matched, values, sample, get, describe, table, kpi]: [Value; 8] = result?.try_into().unwrap();

        assert_eq!(plain["hits"], json!([{"_id":"a","title":"Solar plans"}]));
        assert_eq!(
            matched["hits"],
            json!([{
                "_id":"a","title":"Solar plans",
                "_matches":{"sections":{"total":1,"items":[{"_offset":1,"text":"Solar installation"}]}}
            }])
        );
        assert_eq!(values["values"], json!({"Visible":2}));
        assert_eq!(
            get,
            json!([
                {"_id":"a","_source":{"title":"Solar plans"}},
                {"_id":"b","_source":{"title":"Other plans"}}
            ])
        );
        let mut sample = sample.as_array().unwrap().clone();
        sample.sort_by_key(|row| row["_id"].as_str().unwrap().to_owned());
        assert_eq!(json!(sample), get);
        assert_eq!(describe["index"], name);
        let rows = table["rows"].as_array().unwrap();
        let hits = kpi["hits"]["hits"].as_array().unwrap();
        for (rows, key) in [(rows, "document"), (hits, "_source")] {
            let mut titles = rows
                .iter()
                .map(|row| {
                    let source = &row[key];
                    assert_eq!(source.as_object().unwrap().len(), 1);
                    source["title"].as_str().unwrap()
                })
                .collect::<Vec<_>>();
            titles.sort_unstable();
            assert_eq!(titles, ["Other plans", "Solar plans"]);
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
async fn elasticsearch_tools_search_get_sample_and_discover_only_scoped_data() {
    let client = Client::new(
        &std::env::var("SIGMIE_TEST_ELASTICSEARCH").unwrap(),
        Engine::Elasticsearch,
    )
    .unwrap();
    let name = format!(
        "sigmie-rust-ai-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
    );
    let props = Properties::from_raw(&json!({
        "title":{"type":"text"}, "tenant":{"type":"keyword"},
        "secret":{"type":"keyword"}, "brand":{"type":"keyword"},
        "price":{"type":"integer"}, "0":{"type":"keyword"},
        "location":{"type":"geo_point"}, "created":{"type":"date"},
        "sections":{"type":"nested","properties":{
            "kind":{"type":"keyword"}, "body":{"type":"text"}, "note":{"type":"keyword"}
        }}
    }));
    client
        .create_index(
            &name,
            &json!({"number_of_shards":1,"number_of_replicas":0}),
            &json!({"properties":props.to_raw()}),
        )
        .await
        .unwrap();
    let result = live_requests(client.clone(), &name, props).await;
    client.delete_index(&name).await.unwrap();
    let [
        search,
        matches,
        get,
        sample,
        filtered,
        terms,
        numeric,
        date,
        geo,
        defaults,
        zero,
        scoped_values,
        keyword,
        parent_facets,
        capped,
        schema,
    ] = result.unwrap();
    assert_eq!(search["total"], 2);
    assert_eq!(
        search["hits"][0],
        json!({"_id":"7","0":"source zero","title":"Green basket"})
    );
    assert_eq!(search["facets"]["brand"], json!({"North":1,"South":1}));
    assert_eq!(
        matches["hits"][0]["_matches"]["sections"],
        json!({
            "total":1,"items":[{"_offset":1, "kind":"note", "body":"Bikes"}]
        })
    );
    assert_eq!(parent_facets["total"], 1);
    assert_eq!(parent_facets["facets"]["sections.kind"], json!({"intro":1,"note":1}));
    assert_eq!(capped["hits"][0]["_matches"]["sections"]["total"], 2);
    assert_eq!(
        capped["hits"][0]["_matches"]["sections"]["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(schema["index"], name);
    let sections = schema["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|field| field["name"] == "sections")
        .unwrap();
    assert!(
        sections["subfields"]
            .as_array()
            .unwrap()
            .iter()
            .any(|field| field["name"] == "kind")
    );
    assert_eq!(
        get.as_array()
            .unwrap()
            .iter()
            .map(|doc| doc["_id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["8", "7"]
    );
    assert_eq!(
        get[1]["_source"],
        json!({"0":"source zero","sections":[{"body":"Baskets"},{"body":"Bikes"}]})
    );
    assert_eq!(scoped_values["values"], json!({"North":1}));
    assert_eq!(keyword["total"], 1);
    assert_eq!(keyword["hits"][0], json!({"_id":"7","title":"Green basket"}));
    assert_eq!(sample.as_array().unwrap().len(), 2);
    for doc in sample.as_array().unwrap() {
        assert!(matches!(doc["_id"].as_str(), Some("7" | "8")));
        assert!(doc["_source"]["title"].is_string());
    }
    for response in [&search, &matches, &get, &sample, &defaults] {
        assert!(!response.to_string().contains("private"));
        assert!(!response.to_string().contains("hidden-vector"));
    }
    assert_eq!(filtered["total"], 1);
    assert!(filtered.get("facets").is_none());
    assert_eq!(terms["truncated"], true);
    assert_eq!(terms["other_documents"], 1);
    assert_eq!(terms["values"].as_object().unwrap().len(), 1);
    assert_eq!(numeric["values"]["min"], json!(12.0));
    assert_eq!(numeric["values"]["max"], json!(20.0));
    assert_eq!(date["values"]["count"], 2);
    assert_eq!(geo["hits"][0]["_id"], "8");
    assert_eq!(defaults["hits"][0]["unmapped"], "public extra");
    assert_eq!(zero["hits"][0], json!({"_id":"7"}));
}

async fn live_requests(client: Client, name: &str, properties: Properties) -> Result<[Value; 16], Error> {
    let documents = [
        ("7", "allowed", "North", 12, 12.0, "Green basket"),
        ("8", "allowed", "South", 20, 0.0, "Red bike"),
        ("9", "forbidden", "East", 40, 4.0, "Hidden wagon"),
    ]
    .map(|(id, tenant, brand, price, lat, title)| BulkOperation::Index {
        id: Some(id.into()),
        source: json!({
            "tenant":tenant, "brand":brand, "price":price, "title":title,
            "created":if id == "7" {"2024-01-01"} else {"2024-03-01"},
            "location":{"lat":lat,"lon":0},
            "secret":"private value", "_embeddings":{"note":"hidden-vector"},
            "0":"source zero",
            "unmapped":"public extra",
            "sections":[{"kind":"intro","body":"Baskets","note":"private intro"},
                        {"kind":"note","body":"Bikes","note":"private note"}]
        }),
    });
    client.bulk(name, &documents, Refresh::WaitFor, false).await?;
    let index = SigmieIndex::new(client, name, properties)?;
    let tools = IndexTools::new(&index)
        .with_base_filters("tenant:'allowed'")?
        .with_default_fields(["title"])
        .with_private_fields(["tenant", "secret", "sections.note"]);
    let search = tools.result(IndexTool::Search, &json!({
        "query":"","filters":"price>=12","sort":"price:asc","facets":"brand","fields":"title,0,secret,_embeddings"
    })).await?;
    let matches = tools
        .result(
            IndexTool::Search,
            &json!({
                "query":"","filters":"sections:{kind:'note'}","sort":"price:asc","matches":"sections:4"
            }),
        )
        .await?;
    let get = tools
        .result(
            IndexTool::GetDocuments,
            &json!({"ids":["8",9,7,"8","missing"], "fields":"0,sections.body,tenant,secret"}),
        )
        .await?;
    let sample = tools
        .result(IndexTool::SampleDocuments, &json!({"limit":20,"fields":null}))
        .await?;
    let filtered = tools
        .result(IndexTool::Search, &json!({"query":"","facet_filters":"brand:'North'"}))
        .await?;
    let terms = tools
        .result(IndexTool::FilterValues, &json!({"field":"brand","limit":1}))
        .await?;
    let numeric = tools.result(IndexTool::FilterValues, &json!({"field":"price"})).await?;
    let date = tools
        .result(IndexTool::FilterValues, &json!({"field":"created"}))
        .await?;
    let geo = tools
        .result(IndexTool::Search, &json!({"sort":"location[0,0]:km:asc","per_page":1}))
        .await?;
    let zero = tools
        .result(
            IndexTool::Search,
            &json!({"sort":"price:asc","fields":"secret","per_page":1}),
        )
        .await?;
    let defaults = IndexTools::new(&index)
        .with_base_filters("tenant:'allowed'")?
        .with_private_fields(["tenant", "secret", "sections.note"])
        .result(IndexTool::Search, &json!({"sort":"price:asc"}))
        .await?;
    let scoped_values = tools
        .result(
            IndexTool::FilterValues,
            &json!({
                "field":"brand", "filters":"price<20 AND secret:'private value'"
            }),
        )
        .await?;
    let keyword = tools
        .result(
            IndexTool::Search,
            &json!({
                "query":"Green basket", "sort":null, "filters":null, "facets":null, "facet_filters":null,
                "per_page":null, "page":null, "fields":null, "matches":null
            }),
        )
        .await?;
    let parent_facets = tools
        .result(
            IndexTool::Search,
            &json!({
                "query":"","facets":"sections.kind","facet_filters":"brand:'North'"
            }),
        )
        .await?;
    let capped = tools
        .result(
            IndexTool::Search,
            &json!({
                "query":"","filters":"sections:{kind:*}","sort":"price:asc","matches":"sections.kind:9, sections.body:1"
            }),
        )
        .await?;
    let schema = tools.result(IndexTool::Describe, &json!({})).await?;
    Ok([
        search,
        matches,
        get,
        sample,
        filtered,
        terms,
        numeric,
        date,
        geo,
        defaults,
        zero,
        scoped_values,
        keyword,
        parent_facets,
        capped,
        schema,
    ])
}

#[tokio::test]
async fn ai_analytics_propagates_nested_base_filter_scope_into_nested_aggregations() {
    let properties = Properties::new([
        Field::new("created_at", "date"),
        Field::container(
            "items",
            "nested",
            Properties::new([Field::new("tenant_id", "keyword"), Field::new("amount", "integer")]),
        ),
    ]);
    let (index, server) = scripted(
        vec![json!({
            "hits": {"total": {"value": 1, "relation": "eq"}, "hits": []},
            "aggregations": {
                "result": {
                    "doc_count": 1,
                    "nested.items": {
                        "doc_count": 2,
                        "items": {"doc_count": 1, "metric": {"value": 10.0}}
                    }
                }
            }
        })],
        properties,
    );
    let tools = IndexTools::new(&index)
        .with_base_filters("items.tenant_id:'acme'")
        .unwrap();
    let result = tools
        .result(
            IndexTool::Analytics,
            &json!({
                "widget": "kpi",
                "date_field": "created_at",
                "metric": "sum",
                "field": "items.amount",
                "from": "2026-01-01",
                "to": "2026-02-01"
            }),
        )
        .await
        .unwrap();
    assert_eq!(result["value"], 10.0);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 1);
    let sent = &requests[0];
    let item_filter = sent
        .pointer("/aggs/result/aggs/nested.items/aggs/items/filter")
        .expect("trusted nested base filter must be enforced inside nested.items");
    assert!(item_filter.to_string().contains("items.tenant_id"), "{sent}");
    assert!(item_filter.to_string().contains("acme"), "{sent}");
}
