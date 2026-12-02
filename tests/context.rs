use serde_json::{Value, json};
use sigmie::{
    context::ContextComposer,
    engine::{Document, Hit},
};

fn hit(source: Value) -> Hit {
    Hit {
        document: Document::new(source),
        score: None,
        sort: vec![],
        fields: Value::Null,
        highlight: Value::Null,
        inner_hits: Value::Null,
        raw: Value::Null,
    }
}

#[test]
// PHP NewContextComposerTest::test_context_reads_selected_dotted_fields
fn test_context_reads_selected_dotted_fields() {
    let book = hit(json!({"author":{"name":"Ada","bio":"Long biography"},
        "chapters":[{"title":"First"},{"title":"Second"}],"edition.date":null}));
    let composer = ContextComposer {
        fields: &["author.name", "chapters.title", "edition.date", "author.missing"],
        ..Default::default()
    };
    let selected: Value = serde_json::from_str(&composer.compose(&[book])).unwrap();
    assert_eq!(
        selected,
        json!({"author.name":"Ada","chapters.title":["First","Second"],"edition.date":null})
    );
}

#[test]
fn compose_search_hits_in_returned_order() {
    let guides = [
        hit(json!({"title":"Alpha Guide","body":"First guide","rank":1})),
        hit(json!({"title":"Beta Guide","body":"Second guide","rank":2})),
    ];
    assert!(
        ContextComposer::default()
            .compose(&guides[..1])
            .contains(r#""body":"First guide""#)
    );
    let composer = ContextComposer {
        fields: &["title", "missing"],
        separator: " | ",
    };
    assert_eq!(
        composer.compose(&guides),
        r#"{"title":"Alpha Guide"} | {"title":"Beta Guide"}"#
    );
    let custom = hit(json!({"title":"Custom Context"}));
    assert_eq!(
        composer.compose_with(&[custom], |h| format!(
            "title={}",
            h.document.source["title"].as_str().unwrap()
        )),
        "title=Custom Context"
    );
}

#[tokio::test]
#[ignore = "requires SIGMIE_TEST_ELASTICSEARCH"]
// PHP NewContextComposerTest::it_composes_context_from_elasticsearch_hits
// PHP NewContextComposerTest::it_composes_custom_context_from_elasticsearch_hits
async fn compose_context_from_live_searches() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::engine::{Client, Engine, Refresh};
    use sigmie::search::{
        Field, Properties,
        analysis::Analysis,
        query::{Request, match_query},
    };
    let client = Client::new(&std::env::var("SIGMIE_TEST_ELASTICSEARCH")?, Engine::Elasticsearch)?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let index = format!("sigmie-context-{nonce}");
    let fields = Properties::new([
        Field::new("title", "text"),
        Field::new("body", "text"),
        Field::new("rank", "integer"),
    ]);
    client
        .put_index(&index, &Analysis::default().index_body(&fields, 1, 0))
        .await?;
    let work = async {
        client
            .collection(&index)
            .with_refresh(Refresh::Immediate)
            .merge(&[
                Document::new(json!({"title":"Beta Guide","body":"Second guide","rank":2})),
                Document::new(json!({"title":"Alpha Guide","body":"First guide","rank":1})),
                Document::new(json!({"title":"Custom Context","rank":3})),
            ])
            .await?;
        let mut q = Request::new();
        q.query(match_query("title", "Guide", None, None, None))
            .sort_by(&fields, "rank:asc")?;
        let guides = q.execute(&client, &index).await?.hits()?;
        let custom = q
            .query(match_query("title", "Custom", None, None, None))
            .execute(&client, &index)
            .await?
            .hits()?;
        Ok::<_, Box<dyn std::error::Error>>((guides, custom))
    }
    .await;
    client.delete_index(&index).await?;
    let (guides, custom) = work?;
    assert_eq!(guides.len(), 2);
    assert!(
        ContextComposer::default()
            .compose(&guides[..1])
            .contains(r#""body":"First guide""#)
    );
    let titles = ContextComposer {
        fields: &["title", "missing"],
        separator: " | ",
    };
    assert_eq!(
        titles.compose(&guides),
        r#"{"title":"Alpha Guide"} | {"title":"Beta Guide"}"#
    );
    assert_eq!(
        titles.compose_with(&custom, |hit| format!(
            "title={}",
            hit.document.source["title"].as_str().unwrap()
        )),
        "title=Custom Context"
    );
    Ok(())
}

#[test]
fn context_uses_a_field_object_for_selected_null_and_missing_values() {
    let composer = ContextComposer {
        fields: &["title", "summary", "unknown"],
        ..Default::default()
    };
    assert_eq!(
        composer.compose(&[hit(json!({"title":"Guide","summary":null}))]),
        r#"{"title":"Guide","summary":null}"#
    );
    assert_eq!(composer.compose(&[hit(json!({"film":"Up"}))]), "{}");
}

#[test]
fn default_context_matches_php_prompt_json() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("../parity/ai/context.json")).unwrap();
    for case in cases {
        let fields: Vec<_> = case["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field.as_str().unwrap())
            .collect();
        let composer = ContextComposer {
            fields: &fields,
            ..Default::default()
        };
        assert_eq!(
            composer.compose(&[hit(case["source"].clone())]),
            case["context"].as_str().unwrap()
        );
    }
}

#[test]
fn context_preserves_unsigned_integers_in_caller_constructed_hits() {
    let hits = [hit(json!({"sku":u64::MAX,"nested":[{"sku":9223372036854775808_u64}]}))];
    assert_eq!(
        ContextComposer::default().compose(&hits),
        r#"{"sku":"18446744073709551615","nested":[{"sku":"9223372036854775808"}]}"#
    );
    let selected = ContextComposer {
        fields: &["nested.sku"],
        ..Default::default()
    };
    assert_eq!(selected.compose(&hits), r#"{"nested.sku":"9223372036854775808"}"#);
}

#[test]
fn context_keeps_numbers_outside_the_native_range_when_the_json_parser_accepts_them() {
    // Laravel enables serde_json/arbitrary_precision for all crates in the app.
    let Ok(value) = serde_json::from_str::<Value>(r#"{"exponent":1e400,"sku":18446744073709551616}"#) else {
        return;
    };
    let context = ContextComposer::default().compose(&[hit(value.clone())]);
    let decoded: Value = serde_json::from_str(&context).unwrap();
    assert_eq!(decoded["exponent"], value["exponent"]);
    assert_eq!(decoded["sku"], "18446744073709551616");
}
