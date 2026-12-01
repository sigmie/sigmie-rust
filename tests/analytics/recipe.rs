use serde_json::{Value,json};
use sigmie::{analytics::QueryRecipe,search::Properties};

#[test]
fn php_query_recipe_contract() {
    let mut failures=Vec::new();
    for (line,row) in include_str!("../../parity/analytics/recipe.jsonl").lines().enumerate() {
        let row:Value=serde_json::from_str(row).unwrap();
        let def=&row["definition"];
        let props=Properties::from_raw(&row["mapping"]);
        let result=match row["op"].as_str().unwrap() {
            "create"=>QueryRecipe::from_array(def).map(|r|json!({"normalized":r.to_array(),"hash":r.hash()})),
            "bind"=>QueryRecipe::from_array(def).and_then(|r|r.bind(row["bindings"].as_object().unwrap())).map(|req|json!(req.to_array())),
            "validate"=>QueryRecipe::from_array(def).and_then(|r|r.validate_against(&props).map(|_|json!(true))),
            "filter"=>sigmie::search::parse_filter(&props,row["filter"].as_str().unwrap()).and_then(|p|p.strict()),
            "fingerprint"=>Ok(json!(QueryRecipe::contract_fingerprint(&props))),
            _=>unreachable!()
        };
        // PHP uses reflection to bypass its private constructor twice; Rust rejects these at construction.
        if row["op"]=="validate" && row["case"]=="QueryRecipeTest::it_rejects_invalid_grouped_metrics_and_sort_contracts_during_mapping_validation"
            && def["template"]["widget"]=="grouped_metrics" {
            let expected = if def["template"]["metrics"] == "invalid" {
                "Analytics grouped_metrics metrics must be a JSON array."
            } else {
                "Each grouped_metrics metric must be an object."
            };
            assert_eq!(result, Err(expected.into()));
            continue
        }
        let expected=match row.get("error") {Some(e)=>Err(e.as_str().unwrap().to_owned()),None=>Ok(row["ok"].clone())};
        if result!=expected {failures.push(format!("{} {} {}\nactual {result:?}\nexpected {expected:?}",line+1,row["case"],row["op"]));}
    }
    assert!(failures.is_empty(),"{}",failures.join("\n"));
}

#[tokio::test]
#[ignore = "requires a disposable SIGMIE_TEST_URL Elasticsearch endpoint"]
async fn bound_recipes_count_distinct_dates() -> Result<(), Box<dyn std::error::Error>> {
    use sigmie::analytics::{Dashboard, Direction, GroupedMetric, GroupedMetrics, Kpi, Metric, Widget};
    use sigmie::engine::{Client, Document, Engine, Refresh};
    let client=Client::new(&std::env::var("SIGMIE_TEST_URL")?,Engine::Elasticsearch)?;
    let nonce=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let index=format!("sigmie-recipe-dates-{}-{nonce}",std::process::id());
    let fields=json!({"occurred_at":{"type":"date"},"category":{"type":"keyword"}});
    let props=Properties::from_raw(&fields);
    client.create_index(&index,&json!({"number_of_shards":1,"number_of_replicas":0}),&json!({"properties":fields})).await?;
    let result=async {
        let docs=["2024-01-01T00:00:00Z","2024-01-01T01:00:00Z"].map(|date| Document::new(json!({"occurred_at":date,"category":"a"})));
        client.collection(&index).with_refresh(Refresh::Immediate).merge(&docs).await?;
        let examples=include_str!("../../parity/analytics/recipe.jsonl").lines().map(|line|serde_json::from_str::<Value>(line).unwrap())
            .filter(|r|r["case"]=="QueryRecipeTest::a_recipe_accepts_distinct_date_values" && r["op"]=="bind").collect::<Vec<_>>();
        assert_eq!(examples.len(),2);
        for example in examples {
            let recipe=QueryRecipe::from_array(&example["definition"])?;
            let bound=recipe.validate_against(&props)?.bind(example["bindings"].as_object().unwrap())?;
            let args=bound.to_array();
            let text=|key:&str|args.get(key).and_then(Value::as_str).unwrap();
            let mut dashboard=Dashboard::default();
            let specs:Value;
            let metrics;
            let expected_path=match text("widget") {
                "kpi"=>{
                    assert_eq!(text("metric"),"unique");
                    dashboard.add(Widget::Kpi(Kpi {name:"dates",date_field:text("date_field"),from:text("from"),to:text("to"),metric:Metric::Unique(text("field"))}));
                    "/dates/value"
                },
                "grouped_metrics"=>{
                    specs=serde_json::from_str(text("metrics"))?;
                    let spec=&specs[0];
                    assert_eq!(spec["metric"],"unique");
                    metrics=[GroupedMetric{key:spec["key"].as_str().unwrap(),label:None,metric:Some(Metric::Unique(spec["field"].as_str().unwrap()))}];
                    dashboard.add(Widget::GroupedMetrics(GroupedMetrics {name:"dates",date_field:text("date_field"),from:text("from"),to:text("to"),group_by:text("group_by"),
                        metrics:&metrics,sort_metric:metrics[0].key,limit:10u32.try_into()?,direction:Direction::Descending,min_count:None,bucket_aliases:&[],aliases_only:false}));
                    "/dates/rows/0/value"
                },
                _=>unreachable!()
            };
            let output=dashboard.execute(&client,&index).await?;
            if output.pointer(expected_path).and_then(Value::as_u64)!=Some(2) {return Err(format!("Expected two distinct dates: {output}").into());}
        }
        Ok(())
    }.await;
    client.delete_index(&index).await?;
    result
}
