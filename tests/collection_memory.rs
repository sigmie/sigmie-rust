use serde_json::{Value, json};
use sigmie::{
    collection::{Collection, InvalidGroupKey, Key},
    engine::Document,
};

fn rows(values: Value) -> Collection<Value> {
    Collection::from_json(values).unwrap()
}

#[test]
fn unique_uses_php_scalar_keys_for_decimal_and_exponent_values() {
    let values = rows(json!([
        1.2345678901234567,
        "1.2345678901235",
        1e-5,
        "1.0E-5",
        1e14,
        "1.0E+14",
        100000000000000_i64,
        1.0,
        "1",
        0.0,
        -0.0,
        "-0"
    ]));
    let keys = values.unique().keys().filter_map(Key::as_index).collect::<Vec<_>>();
    assert_eq!(keys, [0, 2, 4, 6, 7, 9, 10]);
}

fn titles() -> Collection<Value> {
    let documents: Collection<_> = [
        ("Alpha Guide", "public", 1, true),
        ("Beta Guide", "private", 2, true),
        ("Gamma Guide", "public", 3, false),
        ("Delta Guide", "private", 4, false),
    ]
    .into_iter()
    .map(|(title, category, rank, active)| {
        Document::new(json!({
            "title": title, "category": category, "rank": rank, "active": active,
        }))
    })
    .collect();
    documents.map(|document, _| document.source.clone())
}

#[test]
fn keyed_mapping_and_deepen_preserve_sparse_ranks_and_depth() {
    let titles = titles().map_with_keys(|row, _| [(row["rank"].as_i64().unwrap(), row["title"].clone())]);
    assert_eq!(
        titles.clone().into_json(),
        json!({"1":"Alpha Guide","2":"Beta Guide","3":"Gamma Guide","4":"Delta Guide"})
    );
    assert_eq!(
        titles.deepen(None).into_json(),
        json!([{"1":"Alpha Guide"},{"2":"Beta Guide"},{"3":"Gamma Guide"},{"4":"Delta Guide"}])
    );

    let nested = rows(json!({"book":{"author":{"name":"Ada"}}}));
    for (depth, expected) in [
        (Some(0), json!({"book":{"author":{"name":"Ada"}}})),
        (Some(1), json!([{"book":{"author":{"name":"Ada"}}}])),
        (Some(2), json!([{"book":[{"author":{"name":"Ada"}}]}])),
        (None, json!([{"book":[{"author":[{"name":"Ada"}]}]}])),
    ] {
        assert_eq!(nested.clone().deepen(depth).into_json(), expected);
    }
}

#[test]
fn flatten_keeps_group_order_and_respects_depth_and_keys() {
    let groups = titles()
        .map_to_group(|row, _| Some((Key::from_group_value(&row["category"]).unwrap(), row["title"].clone())))
        .into_json_values();
    let expected = json!(["Alpha Guide", "Gamma Guide", "Beta Guide", "Delta Guide"]);
    assert_eq!(groups.clone().flatten(None).into_json(), expected);
    assert_eq!(groups.clone().flatten(Some(1)).into_json(), expected);
    assert_eq!(groups.clone().flatten_with_keys(0), groups);

    let keyed = rows(json!([{"first": "Alpha Guide"}, {"last": "Delta Guide"}]));
    assert_eq!(
        keyed.flatten_with_keys(1).into_json(),
        json!({"first":"Alpha Guide","last":"Delta Guide"})
    );

    let nested = rows(json!([[[["keep"]]]]));
    assert_eq!(nested.clone().flatten(Some(1)).into_json(), json!([[["keep"]]]));
    assert_eq!(nested.flatten(Some(2)).into_json(), json!([["keep"]]));
    assert_eq!(
        rows(json!([[1, 2], [3]])).flatten(Some(0)).into_json(),
        json!([[1, 2], [3]])
    );
}

#[test]
fn access_and_mutation_keep_keys_nulls_and_iteration_order() {
    let mut titles = titles().map(|row, _| row["title"].clone());
    assert_eq!(titles.first(), Some(&json!("Alpha Guide")));
    assert_eq!(titles.last(), Some(&json!("Delta Guide")));
    assert_eq!(titles.index_of(&json!("Delta Guide")), Some(&Key::from(3)));
    assert_eq!(titles.index_of(&json!("Missing Guide")), None);
    assert_eq!(
        titles.keys().filter_map(Key::as_index).collect::<Vec<_>>(),
        [0, 1, 2, 3]
    );
    assert_eq!(titles.len(), 4);
    assert!(!titles.is_empty());
    assert_eq!(titles.get(0), Some(&json!("Alpha Guide")));
    assert_eq!(titles.get(99), None);
    assert!(titles.contains_key(0));
    assert!(!titles.contains_key(99));

    let mut cursor = titles.iter();
    assert_eq!(cursor.next(), Some((&Key::from(0), &json!("Alpha Guide"))));
    assert_eq!(cursor.next(), Some((&Key::from(1), &json!("Beta Guide"))));
    drop(cursor);
    let mut seen = Vec::new();
    titles
        .iter()
        .for_each(|(key, value)| seen.push((key.clone(), value.clone())));
    assert_eq!(seen, titles.clone().into_entries());
    assert_eq!(
        serde_json::from_str::<Value>(&titles.to_json()).unwrap(),
        titles.clone().into_json()
    );

    titles.insert("1", json!("Updated Beta"));
    assert_eq!(titles.push(json!("Epsilon Guide")), Ok(4));
    titles.insert(5, json!("Zeta Guide"));
    assert_eq!(titles.remove(4), Some(json!("Epsilon Guide")));
    assert_eq!(titles.remove(1), Some(json!("Updated Beta")));
    assert_eq!(titles.remove(99), None);
    assert_eq!(
        titles.values().cloned().collect::<Vec<_>>(),
        [
            json!("Alpha Guide"),
            json!("Gamma Guide"),
            json!("Delta Guide"),
            json!("Zeta Guide"),
        ]
    );
    titles.insert("empty", Value::Null);
    assert!(titles.contains_key("empty"));
    assert_eq!(titles.get("empty"), Some(&Value::Null));
    assert_eq!(titles.remove("empty"), Some(Value::Null));
    assert_eq!(titles.push(json!("Eta Guide")), Ok(6));
    titles.clear();
    assert!(titles.is_empty());
    assert_eq!(titles.push(json!("Reset")), Ok(0));
}

#[test]
fn offsets_append_and_convert_numeric_and_bool_keys() {
    let mut rows = Collection::new();
    assert_eq!(rows.push("a"), Ok(0));
    assert_eq!(rows.push("b"), Ok(1));
    for offset in [json!(1.0), json!(1.9), json!(true)] {
        assert_eq!(rows.get(Key::from_offset(&offset).unwrap()), Some(&"b"));
    }
    assert!(!rows.contains_key(Key::from_offset(&json!(2.0)).unwrap()));
    for offset in [json!([]), json!({}), Value::Null] {
        assert_eq!(Key::from_offset(&offset), None);
    }

    let mut negative = Collection::from_entries([(-5, "a")]);
    assert_eq!(negative.push("b"), Ok(-4));
    let mut maximum = Collection::from_entries([(i64::MAX, "a")]);
    assert_eq!(maximum.push("b"), Err("b"));
    maximum.remove(i64::MAX);
    assert_eq!(maximum.push("b"), Ok(i64::MAX));
}

#[test]
fn first_and_last_keep_falsy_values() {
    for value in [json!(0), json!(false), json!(""), Value::Null] {
        assert_eq!(rows(json!([value, 1])).first(), Some(&value));
        assert_eq!(rows(json!([1, value])).last(), Some(&value));
    }
    assert_eq!(Collection::<Value>::new().first(), None);
    assert_eq!(Collection::<Value>::new().last(), None);
}

#[test]
fn filtering_uniqueness_and_grouping_use_document_source_fields() {
    let docs = titles();
    let public = docs.filter(|row, _| row["category"] == "public");
    assert_eq!(public.keys().cloned().collect::<Vec<_>>(), [Key::from(0), Key::from(2)]);
    assert_eq!(
        public.map(|row, _| row["title"].clone()).into_json(),
        json!(["Alpha Guide", "Gamma Guide"])
    );
    let categories = docs.map(|row, _| row["category"].clone()).unique();
    assert_eq!(categories.into_json(), json!(["public", "private"]));
    assert_eq!(
        docs.flat_map(|row, _| {
            if row["rank"] == 1 {
                json!([row["title"], row["category"]])
            } else {
                row["title"].clone()
            }
        })
        .into_json(),
        json!(["Alpha Guide", "public", "Beta Guide", "Gamma Guide", "Delta Guide"])
    );
    assert_eq!(
        docs.unique_by("category")
            .map(|row, _| row["title"].clone())
            .into_json(),
        json!(["Alpha Guide", "Beta Guide"])
    );
    let groups = docs.group_by("category").unwrap();
    assert_eq!(
        groups.keys().cloned().collect::<Vec<_>>(),
        [Key::from("public"), Key::from("private")]
    );
    assert_eq!(
        groups.get("public").unwrap(),
        &[docs.get(0).unwrap().clone(), docs.get(2).unwrap().clone()]
    );
    assert_eq!(
        groups.get("private").unwrap(),
        &[docs.get(1).unwrap().clone(), docs.get(3).unwrap().clone()]
    );
}

#[test]
fn group_by_distinguishes_null_from_missing_and_skips_scalar_rows() {
    let data = rows(json!([
        "skip",
        {"title":"A","category":null},
        {"title":"B","category":"public"},
        {"title":"missing"},
        {"title":"C","category":"public"},
    ]));
    let groups = data.group_by("category").unwrap();
    assert_eq!(
        groups.keys().cloned().collect::<Vec<_>>(),
        [Key::from(""), Key::from("public")]
    );
    assert_eq!(groups.get("").unwrap(), &[json!({"title":"A","category":null})]);
    assert_eq!(groups.get("public").unwrap().len(), 2);
    assert_eq!(
        data.unique_by("category")
            .map(|row, _| row["title"].clone())
            .into_json(),
        json!(["A", "B"])
    );
    assert_eq!(
        rows(json!([{"category": []}])).group_by("category"),
        Err(InvalidGroupKey)
    );
}

#[test]
fn decimals_remain_distinct_and_signed_zeros_share_a_group() {
    let prices = rows(json!([{"price":1.25},{"price":1.75},{"price":1.25}]));
    assert_eq!(
        prices.group_by("price").unwrap().into_json(),
        json!({"1.25":[{"price":1.25},{"price":1.25}],"1.75":[{"price":1.75}]})
    );
    assert_eq!(
        prices
            .map_to_group(|row, _| Some((Key::from_group_value(&row["price"]).unwrap(), row["price"].clone())))
            .into_json(),
        json!({"1.25":[1.25,1.25],"1.75":[1.75]})
    );
    let zeros = rows(json!([{"amount":-0.0},{"amount":0.0},{"amount":0}]));
    let groups = zeros.group_by("amount").unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups.get(0).unwrap().len(), 3);
    for (value, key) in [
        (json!(1e-5), "1.0e-5"),
        (json!(1e17), "1.0e+17"),
        (json!(1e16), "10000000000000000"),
    ] {
        assert_eq!(Key::from_group_value(&value), Ok(Key::from(key)));
    }
}

#[test]
fn dictionary_and_group_callbacks_produce_ordered_results() {
    let docs = titles();
    assert_eq!(
        docs.map_to_dictionary(|row, _| (row["title"].as_str().unwrap().to_owned(), row["rank"].clone()))
            .into_json(),
        json!({"Alpha Guide":1,"Beta Guide":2,"Gamma Guide":3,"Delta Guide":4})
    );
    assert_eq!(
        docs.map_to_group(|row, _| Some((row["category"].as_str().unwrap().to_owned(), row["title"].clone())))
            .into_json(),
        json!({"public":["Alpha Guide","Gamma Guide"],"private":["Beta Guide","Delta Guide"]})
    );
    let grouped =
        rows(json!(["x"])).map_to_group(|value, _| Some((Key::from_group_value(&Value::Null).unwrap(), value.clone())));
    assert_eq!(grouped.into_json(), json!({"":["x"]}));
}

#[test]
fn merge_reindexes_only_numeric_keys_and_named_merge_preserves_all_keys() {
    let left = Collection::from_entries([("1", json!("one")), ("name", json!("old"))]);
    let right = Collection::from_entries([
        ("1", json!("new one")),
        ("01", json!("leading zero")),
        ("name", json!("new")),
    ]);
    assert_eq!(
        left.clone().merge(right.clone()).into_entries(),
        [
            (Key::from(0), json!("one")),
            (Key::from("name"), json!("new")),
            (Key::from(1), json!("new one")),
            (Key::from("01"), json!("leading zero"))
        ]
    );
    assert_eq!(
        left.merge_named(right).into_entries(),
        [
            (Key::from(1), json!("new one")),
            (Key::from("name"), json!("new")),
            (Key::from("01"), json!("leading zero"))
        ]
    );
}
