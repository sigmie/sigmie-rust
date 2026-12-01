use serde_json::{Value,json};
use sigmie::{context::ContextComposer, engine::{Document,Hit}};

fn hit(source: Value) -> Hit {
    Hit { document:Document::new(source),score:None, sort:vec![],fields:Value::Null,
        highlight:Value::Null,inner_hits:Value::Null,raw:Value::Null }
}

#[test]
fn test_context_reads_selected_dotted_fields() {
    let book = hit(json!({"author":{"name":"Ada","bio":"Long biography"},
        "chapters":[{"title":"First"},{"title":"Second"}],"edition.date":null}));
    let composer = ContextComposer {fields:&["author.name","chapters.title","edition.date","author.missing"],..Default::default()};
    let selected:Value = serde_json::from_str(&composer.compose(&[book])).unwrap();
    assert_eq!(selected,json!({"author.name":"Ada","chapters.title":["First","Second"],"edition.date":null}));
}

#[test]
fn compose_search_hits_in_returned_order() {
    let guides = [hit(json!({"title":"Alpha Guide","body":"First guide","rank":1})),
                  hit(json!({"title":"Beta Guide","body":"Second guide","rank":2}))];
    assert!(ContextComposer::default().compose(&guides[..1]).contains(r#""body":"First guide""#));
    let composer = ContextComposer { fields:&["title","missing"],separator:" | " };
    assert_eq!(composer.compose(&guides),r#"{"title":"Alpha Guide"} | {"title":"Beta Guide"}"#);
    let custom = hit(json!({"title":"Custom Context"}));
    assert_eq!(composer.compose_with(&[custom], |h|format!("title={}",h.document.source["title"].as_str().unwrap())), "title=Custom Context");
}
