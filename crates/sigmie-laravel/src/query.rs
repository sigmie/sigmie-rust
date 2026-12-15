use laravel::Result;
use laravel::db::Vector;
use laravel::search::{EMBEDDING_COLUMN, Filter, Index, Operator, Search, Sort, Text};
use serde_json::{Map, Value, json};
use sigmie::engine::Engine;
use sigmie::search::query as dsl;

use crate::error::invalid;

pub(crate) fn request(
    index: &Index,
    search: &Search,
    engine: Engine,
    semantic: Option<(&Vector, Option<f64>)>,
) -> Result<Value> {
    build_request(
        index,
        &search.terms,
        &search.filters,
        &search.sort,
        search.offset,
        search.limit,
        &search.options,
        engine,
        semantic,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_request(
    index: &Index,
    terms: &str,
    filters: &[Filter],
    sort_orders: &[Sort],
    offset: u64,
    limit: Option<u64>,
    options: &Map<String, Value>,
    engine: Engine,
    semantic: Option<(&Vector, Option<f64>)>,
) -> Result<Value> {
    let terms = terms.trim();
    let mut clauses = json!({});
    if semantic.is_none() && !terms.is_empty() {
        let escaped = terms.replace('\\', "\\\\").replace('*', "\\*").replace('?', "\\?");
        let fields: Vec<_> = index
            .fields
            .iter()
            .filter_map(|field| {
                let rule = field.text?;
                let predicate = match rule {
                    Text::Contains | Text::Prefix => {
                        let pattern = if rule == Text::Contains {
                            format!("*{escaped}*")
                        } else {
                            format!("{escaped}*")
                        };
                        json!({"wildcard": {field.name: {"value": pattern, "case_insensitive": true, "boost": field.weight}}})
                    }
                    Text::FullText => json!({"match": {field.name: {"query": terms, "boost": field.weight}}}),
                };
                Some(predicate)
            })
            .collect();
        if fields.is_empty() {
            return Err(invalid(format!("{} has no fields marked for text search", index.model)));
        }
        clauses["should"] = fields.into();
        clauses["minimum_should_match"] = json!(1);
    }
    if !filters.is_empty() {
        clauses["filter"] = filters
            .iter()
            .map(|filter| predicate(index, filter))
            .collect::<Result<Vec<_>>>()?
            .into();
    }

    let mut sort: Vec<_> = sort_orders
        .iter()
        .map(|order| json!({(exact_field(index, &order.field)): if order.descending { "desc" } else { "asc" }}))
        .collect();
    if sort.is_empty() && (semantic.is_some() || !terms.is_empty()) {
        sort.push(json!({"_score": "desc"}));
    }
    if !sort_orders.iter().any(|order| order.field == index.key) {
        sort.push(json!({exact_field(index, index.key): "desc"}));
    }

    let mut body = json!({
        "query": {"bool": clauses},
        "sort": sort,
        "from": offset,
        "size": limit.unwrap_or(1000),
        "_source": [index.key],
        "track_total_hits": true,
    });
    if let Some((vector, minimum)) = semantic {
        if index.dimensions.map(|d| d as usize) != Some(vector.len()) {
            return Err(invalid(
                "The query vector must match the model's declared embedding dimensions.",
            ));
        }
        if vector.is_empty() || vector.iter().any(|v| !v.is_finite()) || vector.iter().all(|v| *v == 0.0) {
            return Err(invalid("Cosine similarity needs a finite, nonzero query vector."));
        }
        // Both engines require nonnegative scores. Add the same offset to the score and cutoff.
        let script = match engine {
            Engine::Elasticsearch => "Math.max(0.0, 1.0 + cosineSimilarity(params.vector, 'embedding'))",
            Engine::OpenSearch => "Math.max(0.0, 1.0 + cosineSimilarity(params.vector, doc['embedding']))",
        };
        let filtered = dsl::boolean(
            vec![],
            vec![],
            vec![],
            vec![body["query"].take(), dsl::exists(EMBEDDING_COLUMN)],
        );
        body["query"] = dsl::function_score(filtered, script, json!({"vector": &vector[..]}), "replace");
        if let Some(cutoff) = minimum {
            if !cutoff.is_finite() || !(-1.0..=1.0).contains(&cutoff) {
                return Err(invalid(
                    "Cosine similarity cutoff must be finite and between -1.0 and 1.0.",
                ));
            }
            body["min_score"] = json!(1.0 + cutoff);
        }
    }
    for (name, value) in options {
        match name.as_str() {
            "explain" if value.is_boolean() => body["explain"] = value.clone(),
            "explain" => return Err(invalid("Sigmie search option `explain` requires a boolean.")),
            _ => return Err(invalid(format!("Unsupported Sigmie search option {name:?}."))),
        }
    }
    Ok(body)
}

fn exact_field(index: &Index, field: &str) -> String {
    if index.field(field).is_some_and(|field| field.text.is_some()) {
        format!("{field}.exact")
    } else {
        field.to_owned()
    }
}

fn predicate(index: &Index, filter: &Filter) -> Result<Value> {
    let name = exact_field(index, &filter.field);
    let exists = json!({"exists": {"field": name}});
    let value = &filter.value;
    let query = match filter.operator {
        Operator::Eq if value.is_null() => json!({"bool": {"must_not": [exists]}}),
        Operator::Ne if value.is_null() => exists,
        Operator::Eq => json!({"term": {name: value}}),
        Operator::Ne => json!({"bool": {"filter": [exists], "must_not": [{"term": {name: value}}]}}),
        Operator::In | Operator::NotIn => {
            let values = value
                .as_array()
                .ok_or_else(|| invalid("Sigmie membership filters require an array"))?;
            let negative = filter.operator == Operator::NotIn;
            if negative && values.is_empty() {
                return Ok(json!({"match_all": {}}));
            }
            // SQL's NOT IN never matches if its list contains NULL.
            if negative && values.contains(&Value::Null) {
                return Ok(json!({"match_none": {}}));
            }
            let values: Vec<_> = values.iter().filter(|v| !v.is_null()).collect();
            if values.is_empty() {
                return Ok(json!({"match_none": {}}));
            }
            let terms = json!({"terms": {name: values}});
            if negative {
                json!({"bool": {"filter": [exists], "must_not": [terms]}})
            } else {
                terms
            }
        }
        operator => {
            let bound = match operator {
                Operator::Lt => "lt",
                Operator::Le => "lte",
                Operator::Gt => "gt",
                Operator::Ge => "gte",
                _ => return Err(invalid(format!("Unsupported Sigmie filter operator {operator:?}"))),
            };
            if value.is_null() {
                return Ok(json!({"match_none": {}}));
            }
            json!({"range": {name: {bound: value}}})
        }
    };
    Ok(query)
}

#[cfg(test)]
mod tests {
    use laravel::http::StatusCode;
    use laravel::search::{Field, Kind};

    use super::*;
    use crate::SearchError;

    const SEARCHABLE_KEY_FIELDS: &[Field] = &[Field {
        name: "sku",
        kind: Kind::Text,
        optional: false,
        text: Some(Text::FullText),
        weight: 1,
        filter: false,
        sort: false,
    }];

    const TITLE_FIELDS: &[Field] = &[Field {
        name: "title",
        kind: Kind::Text,
        optional: false,
        text: Some(Text::FullText),
        weight: 1,
        filter: false,
        sort: false,
    }];

    fn vector_index() -> Index {
        Index {
            name: "recipes".into(),
            model: "Recipe",
            key: "id",
            key_kind: Kind::Integer,
            fields: TITLE_FIELDS,
            dimensions: Some(3),
        }
    }

    #[test]
    fn min_similarity_must_be_finite_and_within_cosine_bounds() {
        let index = vector_index();
        let vector = Vector::from(vec![1.0, 0.0, 0.0]);
        let options = Map::new();

        for invalid_cutoff in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.01, 1.01] {
            let error = build_request(
                &index,
                "pasta",
                &[],
                &[],
                0,
                Some(10),
                &options,
                Engine::Elasticsearch,
                Some((&vector, Some(invalid_cutoff))),
            )
            .unwrap_err();
            assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY, "{invalid_cutoff:?}");
            assert!(matches!(
                error.downcast_ref::<SearchError>(),
                Some(SearchError::InvalidInput(_))
            ));
        }

        for (cutoff, expected_min_score) in [(-1.0, 0.0), (0.0, 1.0), (0.7, 1.7), (1.0, 2.0)] {
            let body = build_request(
                &index,
                "pasta",
                &[],
                &[],
                0,
                Some(10),
                &options,
                Engine::Elasticsearch,
                Some((&vector, Some(cutoff))),
            )
            .unwrap();
            let actual = body["min_score"].as_f64().unwrap();
            assert!((actual - expected_min_score).abs() < 1e-12, "{cutoff} -> {actual}");
        }
    }

    #[test]
    fn text_mapped_key_uses_exact_subfield_for_tiebreaker_sort() {
        let index = Index {
            name: "products".into(),
            model: "Product",
            key: "sku",
            key_kind: Kind::Text,
            fields: SEARCHABLE_KEY_FIELDS,
            dimensions: None,
        };
        let body = build_request(
            &index,
            "tea",
            &[],
            &[],
            0,
            Some(10),
            &Map::new(),
            Engine::Elasticsearch,
            None,
        )
        .unwrap();
        assert_eq!(body["sort"], json!([{"_score": "desc"}, {"sku.exact": "desc"}]));
        assert_eq!(exact_field(&index, "sku"), "sku.exact");

        let plain_key = vector_index();
        assert_eq!(exact_field(&plain_key, "id"), "id");
    }
}
