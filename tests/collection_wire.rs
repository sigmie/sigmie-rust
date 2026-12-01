use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread::{self, JoinHandle},
};

use serde_json::{Value,json};
use sigmie::{
    engine::{Client, Collection, Document, Engine, Error},
    search::{Field, Properties},
    semantic::{FieldKind, SemanticField},
};

struct Request {
    line: String,
    body: String,
}

impl Request {
    fn lines(&self) -> Vec<Value> {
        self.body.lines().map(|line|serde_json::from_str(line).unwrap()).collect()
    }
}

// Exercise the real transport; only the engine's reply is scripted.
fn fixture(replies: Vec<Value>) -> (Collection, JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        replies.into_iter().map(|reply| {
            let (mut stream,_) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header == "\r\n" {break;}
                if let Some(size) = header.strip_prefix("content-length: ") { length = size.trim().parse().unwrap(); }
            }
            let mut body = vec![0;length];
            reader.read_exact(&mut body).unwrap();
            let reply = reply.to_string();
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",reply.len()).unwrap();
            Request {line, body: String::from_utf8(body).unwrap()}
        }).collect()
    });
    let props = Properties::new([Field::new("title","keyword")]);
    let mut field = SemanticField::new("label",[]);
    field.kind = FieldKind::Combo(vec!["title".into()]);
    let col = Client::new(&endpoint,Engine::Elasticsearch).unwrap().collection("movies")
        .with_properties(props).with_semantic_fields([field]);
    (col,server)
}

fn patch() -> Document {Document::new(json!({"title":"Matrix"})).with_id("1")}

fn ok(action: &str,id:&str) -> Value {
    json!({"items":[{(action):{"status":201,"_id":id,"_index":"movies"}}]})
}

#[tokio::test]
async fn missing_index_uses_upsert_but_missing_document_uses_create() {
    let missing_index = json!({"docs":[{"_id":"1","error":{"type":"index_not_found_exception"}}]});
    let (col, server) = fixture(vec![missing_index.clone(),ok("update","1"),json!({"docs":[{"_id":"1","found":false}]}),ok("create","1")]);
    for _ in 0..2 { col.merge(&[patch()]).await.unwrap(); }
    let requests = server.join().unwrap();
    let source = json!({"title":"Matrix","label":"Matrix"});
    assert_eq!(requests[0].line,"POST /movies/_mget HTTP/1.1\r\n");
    assert_eq!(requests[0].lines(),[json!({"ids":["1"]})]);
    assert_eq!(requests[1].lines(),[json!({"update":{"_id":"1"}}),json!({"doc":source,"doc_as_upsert":true})]);
    assert_eq!(requests[3].lines(),[json!({"create":{"_id":"1"}}),source]);
    let (col,server) = fixture(vec![missing_index]);
    assert_eq!(col.require_alias().merge(&[patch()]).await.unwrap_err().kind(),Some("index_not_found_exception"));
    assert_eq!(server.join().unwrap().len(),1);
}

#[tokio::test]
async fn snapshot_errors_and_missing_revision_abort_before_writing() {
    for (item,status,kind) in [
        (json!({"_id":"1","status":403,"error":{"type":"security_exception"}}),Some(403),Some("security_exception")),
        (json!({"_id":"1","found":true}),Some(400),Some("illegal_argument_exception")),
        (json!({"_id":"1","found":true,"_source":{},"_index":"movies","_seq_no":1}),None,None),
        (json!({"_id":"wrong","found":false}),None,None),
    ] {
        let (col,server) = fixture(vec![json!({"docs":[item]})]);
        let error = col.merge(&[patch()]).await.unwrap_err();
        assert_eq!(error.status(),status);
        assert_eq!(error.kind(),kind);
        if status == Some(400) { assert_eq!(error.reason(),Some("Cannot patch document '1' without _source.")); }
        assert_eq!(server.join().unwrap().len(),1);
    }
}

#[tokio::test]
async fn split_patch_batches_keep_confirmed_results_on_bulk_and_read_failure() {
    for response in [
        vec![json!({"docs":[{"_id":"1","found":false}]}),json!({"items":[{"create":{"status":409,"_id":"1","error":{"type":"version_conflict_engine_exception"}}}]})],
        vec![json!({"docs":[{"_id":"1","status":403,"error":{"type":"security_exception"}}]})],
    ] {
        let replies = [vec![ok("update","1")],response].concat();
        let (col,server) = fixture(replies);
        let first = Document::new(json!({"status":"draft"})).with_id("1");
        let err = col.merge(&[first,patch()]).await.unwrap_err();
        match err {
            Error::Bulk(items) => {
                assert_eq!(items.items.len(),2);
                assert_eq!(items.items[0].index.as_deref(),Some("movies"));
                assert_eq!(items.items[1].id.as_deref(),Some("1"));
                assert_eq!(items.items[1].status,409);
            }
            Error::BulkInterrupted{partial,cause} => {
                assert_eq!(partial.items.len(),1);
                assert_eq!(partial.items[0].id.as_deref(),Some("1"));
                assert_eq!(cause.status(),Some(403));
            }
            _ => panic!("{err:?}"),
        }
        let requests = server.join().unwrap();
        assert!(requests[0].line.contains("/_bulk"));
        assert!(requests[1].line.contains("/_mget"));
    }
}

#[tokio::test]
async fn independent_combo_skips_snapshot_and_only_clears_an_explicit_source() {
    let (col,server) = fixture(vec![ok("update","1");4]);
    let mut field = SemanticField::new("label",[sigmie::semantic::VectorField::accuracy(1,2).unwrap()]);
    field.kind = FieldKind::Combo(vec!["title".into()]);
    let col = col.with_properties(Properties::new([Field::new("title","text")]))
        .with_semantic_fields([field])
        .with_embedding_provider("default",std::sync::Arc::new(FixedProvider(Default::default())));
    let clears = [Value::Null,json!(""),json!([])];
    col.merge(&[Document::new(json!({"status":"draft"})).with_id("1")]).await.unwrap();
    for clear in &clears {
        col.merge(&[Document::new(json!({"title":clear})).with_id("1")]).await.unwrap();
    }
    let requests = server.join().unwrap();
    assert_eq!(requests[0].lines()[1]["doc"],json!({"status":"draft"}));
    for (request, clear) in requests[1..].iter().zip(clears) {
        assert_eq!(request.lines()[1]["doc"],json!({"title":clear,"label":null,"_embeddings":{"label":null}}));
    }
}

#[tokio::test]
async fn combo_reads_both_dotted_representations_and_writes_only_in_mapped_containers() {
    let (col,server) = fixture(vec![ok("create","1")]);
    let props = Properties::from_raw(&json!({"order.item":{"type":"object","properties":{"name":{"type":"keyword"}}},"info":{"type":"object","properties":{"name":{"type":"keyword"}}}}));
    let fields = [("order.item.label","name"),("info.label","name"),("summary","info.name")].map(|(path,input)|{
        let mut field = SemanticField::new(path,[]);
        field.kind = FieldKind::Combo(vec![input.into()]);
        field
    });
    let doc = col.with_properties(props).with_semantic_fields(fields).add(Document::new(json!({
        "info.name":"Ada","info":{"name":"Grace"},"order.item":{"name":"book"},"order":{"item":{"name":"other"}}
    }))).await.unwrap();
    assert_eq!(doc.source["summary"],"Ada Grace");
    assert_eq!(doc.source["info.label"],"Ada");
    assert_eq!(doc.source["info"]["label"],"Grace");
    assert_eq!(doc.source["order.item"]["label"],"book");
    assert_eq!(doc.source["order"]["item"],json!({"name":"other"}));
    assert_eq!(server.join().unwrap()[0].lines()[1],doc.source);
}

#[test]
fn public_validator_matches_php_errors_and_full_paths() {
    let golden:Value=serde_json::from_str(include_str!("../parity/collection/validation.json")).unwrap();
    let props = Properties::from_raw(&golden["properties"]);
    for case in golden["cases"].as_array().unwrap() {
        let error = props.validate_document(&case["source"]).err();
        assert_eq!(error.as_deref(),case["error"].as_str(),"{case}");
    }
    let error = props.validate_document(&json!({"cast.role":1,"cast":[{"role":2}]})).unwrap_err();
    assert_eq!(error,"Document validation failed: The field cast.role mapped as keyword must be a string");
}

#[tokio::test]
async fn collection_reports_php_validation_errors_without_sending_the_batch() {
    let golden:Value=serde_json::from_str(include_str!("../parity/collection/validation.json")).unwrap();
    let props = Properties::from_raw(&golden["properties"]);
    let cases = golden["cases"].as_array().unwrap();
    let valid = cases.iter().filter(|case|case["error"].is_null()).count();
    let (col,server) = fixture(vec![ok("create","generated");valid]);
    let col = col.with_properties(props).with_semantic_fields([]);
    for case in cases {
        let source = &case["source"];
        let result = col.add(Document::new(source.clone())).await;
        if let Some(expected)=case["error"].as_str() {
            let error = result.unwrap_err();
            assert!(matches!(error,Error::Validation(_)));
            assert_eq!(error.to_string(),expected);
        } else {
            assert_eq!(&result.unwrap().source,source);
        }
    }
    assert_eq!(server.join().unwrap().len(),valid);
}

#[tokio::test]
async fn patch_reads_the_routed_physical_write_index_and_writes_through_the_alias() {
    let (col, server) = fixture(vec![
        json!({"docs":[{"_id":"1","error":{"type":"illegal_argument_exception","reason":"alias [movies] has more than one index associated with it"}}]}),
        json!({"read":{"aliases":{"movies":{"is_write_index":false}}},"123456":{"aliases":{"movies":{"is_write_index":true,"routing":"default","index_routing":"east"}}}}),
        json!({"docs":[{"_id":"1","_index":"123456","found":true,"_source":{"title":"Matrix","label":"Matrix"},"_seq_no":18,"_primary_term":2}]}),
        ok("update","1"),
    ]);
    col.require_alias().only(["nothing"]).merge(&[patch()]).await.unwrap();
    let requests = server.join().unwrap();
    assert_eq!(requests[2].line,"POST /123456/_mget?routing=east HTTP/1.1\r\n");
    assert_eq!(requests[2].lines(),[json!({"ids":["1"]})]);
    assert!(requests[3].line.contains("/movies/_bulk"));
    assert!(requests[3].line.contains("require_alias=true"));
    let body = requests[3].lines();
    assert_eq!(body[0],json!({"update":{"_id":"1","if_seq_no":18,"if_primary_term":2}}));
    assert_eq!(body[1]["script"]["params"],json!({"index":"123456","changes":[]}));
}

#[tokio::test]
async fn semantic_images_are_validated_even_when_generation_is_disabled() {
    let (col,server) = fixture(vec![ok("create","generated")]);
    let mut image = SemanticField::new("cover",[sigmie::semantic::VectorField::accuracy(1,8).unwrap()]);
    image.kind = FieldKind::Image;
    let col = col.with_semantic_fields([image]).populate_embeddings(false);
    assert!(matches!(col.add(Document::new(json!({"cover":["not an image"]}))).await.unwrap_err(), Error::Validation(_)));
    let input = json!({"cover":"https://example.com/image.jpg"});
    assert_eq!(col.add(Document::new(input.clone())).await.unwrap().source,input);
    assert_eq!(server.join().unwrap().len(),1);
}

struct FixedProvider(std::sync::Mutex<Vec<String>>);

impl sigmie::semantic::EmbeddingProvider for FixedProvider {
    fn max_batch_size(&self) -> usize { 8 }
    fn embed_batch<'a>(&'a self, inputs:&'a [sigmie::semantic::EmbedInput],_:sigmie::semantic::EmbeddingMode) -> sigmie::semantic::ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(async move {
            self.0.lock().unwrap().extend(inputs.iter().map(|input| input.text.clone()));
            Ok(inputs.iter().map(|_|vec![3.0,4.0]).collect())
        })
    }
}

#[tokio::test]
async fn numeric_nested_fields_searchable_numbers_and_price_boosts_preserve_source_shape() {
    use sigmie::semantic::VectorField;
    let (col,server) = fixture(vec![ok("create","generated")]);
    let props = Properties::new([
        Field::new("code","searchable_number"),
        Field::new("priority","price"),
        Field::container("cast","nested",Properties::new([Field::new("0","text")])),
    ]);
    let mut boosted = VectorField::accuracy(1,2).unwrap();
    boosted.normalize=false;
    boosted.boosted_by=Some("priority".into());
    let fields = [SemanticField::new("code",[boosted]),SemanticField::new("cast.0",[VectorField::accuracy(1,2).unwrap()])];
    let provider = std::sync::Arc::new(FixedProvider(Default::default()));
    let code = fields[0].named_vectors().next().unwrap().1;
    let actor = fields[1].named_vectors().next().unwrap().1;
    let col = col.with_properties(props).with_semantic_fields(fields).with_embedding_provider("default",provider.clone());
    let source = json!({"code":[123,"0042",1.5],"priority":2.5,"cast":[null,{"0":"Sigourney Weaver"}]});
    let doc = col.add(Document::new(source.clone())).await.unwrap();
    assert_eq!(doc.source["_embeddings"]["code"][code],json!([7.5,10.]));
    assert_eq!(doc.source["_embeddings"]["cast"]["0"][actor],json!([0.6,0.8]));
    assert_eq!(doc.source["cast"],source["cast"]);
    assert_eq!(doc.source["code"],source["code"]);
    assert_eq!(*provider.0.lock().unwrap(),["123 0042 1.5","Sigourney Weaver"]);
    assert_eq!(server.join().unwrap()[0].lines()[1],doc.source);
}

#[tokio::test]
async fn collection_hook_replacements_and_post_write_errors_keep_confirmed_ids() {
    use sigmie::engine::{CollectionHook,HookContext};
    use std::sync::Arc;
    struct Replace { fail_after: bool }
    impl CollectionHook for Replace {
        fn process_batch(&self, documents: &mut Vec<Document>, _: &HookContext<'_>) -> Result<(),Error> {
            *documents = vec![Document::new(json!({"title":"Enriched"}))];
            Ok(())
        }
        fn after_batch(&self, documents: &[Document], _: &HookContext<'_>) -> Result<(),Error> {
            assert_eq!(documents[0].index.as_deref(),Some("movies"));
            if self.fail_after { return Err(Error::Validation("after hook failed".into())); }
            Ok(())
        }
    }
    for fail_after in [false,true] {
        let (collection,server) = fixture(vec![ok("create","generated")]);
        let result = collection.with_hook(Arc::new(Replace {fail_after})).add(patch()).await;
        assert_eq!(server.join().unwrap()[0].lines(),[json!({"create":{}}),json!({"title":"Enriched"})]);
        if fail_after {
            let Error::BulkInterrupted {partial,cause} = result.unwrap_err() else { panic!("missing confirmed write"); };
            assert_eq!(partial.items[0].id.as_deref(),Some("generated"));
            assert!(matches!(*cause,Error::Validation(_)));
        } else {
            let doc = result.unwrap();
            assert_eq!(doc.id.as_deref(),Some("generated"));
            assert_eq!(doc.source,json!({"title":"Enriched"}));
        }
    }
}
