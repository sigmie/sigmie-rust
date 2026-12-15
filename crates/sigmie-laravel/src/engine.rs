use std::sync::Arc;

use laravel::Result;
use laravel::db::Vector;
use laravel::search::{Document, EMBEDDING_COLUMN, Engine, Filter, Hits, Index, Kind, Ranking, Search, Sort, Text};
use serde_json::{Map, Value, json};
use sigmie::Sigmie;
use sigmie::engine::{
    BulkOperation, Client, Engine as Backend, Error as EngineError, MultiSearchRequest, Refresh, SearchResponse,
};
use sigmie::search::Properties;
use sigmie::semantic::reciprocal_rank_fusion;

use crate::error::{backend, invalid};
use crate::query::{build_request, request};

/// A Laravel search engine backed by the application's Sigmie singleton.
pub struct SigmieEngine {
    sigmie: Arc<Sigmie>,
}

impl SigmieEngine {
    pub fn new(sigmie: Arc<Sigmie>) -> Self {
        Self { sigmie }
    }

    fn client(&self) -> &Client {
        self.sigmie.client()
    }

    async fn create(&self, index: &Index, mappings: &Value) -> Result<bool> {
        match self.client().create_index(&index.name, &json!({}), mappings).await {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == Some("resource_already_exists_exception") => Ok(false),
            Err(error) => Err(backend(error)),
        }
    }
}

impl Engine for SigmieEngine {
    async fn upsert(&self, index: &Index, documents: &[Document]) -> Result<()> {
        if documents.is_empty() {
            return Ok(());
        }
        check_index(index)?;
        let operations = documents
            .iter()
            .map(|document| replacement(index, document))
            .collect::<Result<Vec<_>>>()?;
        if !self.client().index_exists(&index.name).await.map_err(backend)? {
            self.create(index, &mapping(index, self.client().engine())).await?;
        }
        self.client()
            .bulk(&index.name, &operations, Refresh::WaitFor, false)
            .await
            .map_err(backend)?;
        Ok(())
    }

    async fn delete(&self, index: &Index, keys: &[Value]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        literal_index(&index.name)?;
        let operations = keys
            .iter()
            .map(|value| {
                Ok(BulkOperation::Delete {
                    id: key_id(index, value)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        match self
            .client()
            .bulk(&index.name, &operations, Refresh::WaitFor, false)
            .await
        {
            Ok(result) => {
                if result.items.iter().any(|item| item.status >= 400 && item.status != 404) {
                    return Err(backend(EngineError::InvalidResponse(
                        "unsuccessful bulk delete item without error details",
                    )));
                }
                Ok(())
            }
            Err(EngineError::Bulk(result))
                if result.items.iter().all(|item| {
                    (!item.failed() && (item.status < 400 || item.status == 404))
                        || (item.status == 404 && item.error["type"] == "index_not_found_exception")
                }) =>
            {
                Ok(())
            }
            Err(error @ EngineError::Engine(_)) if missing(&error) => Ok(()),
            Err(error) => Err(backend(error)),
        }
    }

    async fn search(&self, index: &Index, search: &Search) -> Result<Hits> {
        check_index(index)?;
        let client = self.client();
        let body = match &search.ranking {
            Ranking::Text => request(index, search, client.engine(), None)?,
            Ranking::Semantic {
                vector: Some(vector),
                min_similarity,
            } => request(index, search, client.engine(), Some((vector, *min_similarity)))?,
            Ranking::Hybrid {
                vector: Some(vector),
                min_similarity,
                text_weight,
                semantic_weight,
            } => {
                let (bodies, weights) = plan_hybrid(
                    index,
                    &search.terms,
                    &search.filters,
                    &search.sort,
                    &search.options,
                    client.engine(),
                    vector,
                    *min_similarity,
                    *text_weight,
                    *semantic_weight,
                )?;
                let responses = if bodies.len() == 1 {
                    match client.search(&index.name, &bodies[0]).await {
                        Ok(response) => vec![response],
                        Err(error) if missing(&error) => return Ok(Hits::new(Vec::new(), 0)),
                        Err(error) => return Err(backend(error)),
                    }
                } else {
                    let requests: Vec<_> = bodies
                        .into_iter()
                        .map(|body| MultiSearchRequest::new(&index.name, body))
                        .collect();
                    match client.multi_search(&requests).await {
                        Ok(responses) => responses,
                        Err(error) if missing(&error) => return Ok(Hits::new(Vec::new(), 0)),
                        Err(error) => return Err(backend(error)),
                    }
                };
                return fused(index, search, responses, &weights);
            }
            Ranking::Semantic { vector: None, .. } | Ranking::Hybrid { vector: None, .. } => {
                return Err(invalid(
                    "Sigmie needs an application vector. Declare model embedding dimensions and \
                     register an embedder with app.search().embed_with(..).",
                ));
            }
            _ => return Err(invalid("Unsupported Sigmie search ranking.")),
        };
        let response = match client.search(&index.name, &body).await {
            Ok(response) => response,
            Err(error) if missing(&error) => return Ok(Hits::new(Vec::new(), 0)),
            Err(error) => return Err(backend(error)),
        };
        let total = response
            .total()
            .filter(|total| total.relation.as_deref().is_none_or(|r| r == "eq"))
            .ok_or_else(|| bad_response("expected an exact search hit count"))?;
        let keys = raw_hits(response.raw())?
            .iter()
            .map(|hit| hit_key(index, hit).cloned())
            .collect::<Result<_>>()?;
        Ok(Hits::new(keys, total.value).raw(response.into_raw()))
    }

    async fn flush(&self, index: &Index) -> Result<()> {
        literal_index(&index.name)?;
        match self
            .client()
            .delete_by_query(&index.name, &json!({"match_all": {}}), Refresh::Immediate)
            .await
        {
            Ok(_) => Ok(()),
            Err(error) if missing(&error) => Ok(()),
            Err(error) => Err(backend(error)),
        }
    }

    async fn sync_index(&self, index: &Index) -> Result<()> {
        check_index(index)?;
        let mappings = mapping(index, self.client().engine());
        if !self.create(index, &mappings).await? {
            self.client()
                .put_index_mapping(&index.name, &mappings)
                .await
                .map_err(backend)?;
        }
        Ok(())
    }

    async fn delete_index(&self, name: &str) -> Result<bool> {
        literal_index(name)?;
        match self.client().delete_index(name).await {
            Ok(()) => Ok(true),
            Err(error) if missing(&error) => Ok(false),
            Err(error) => Err(backend(error)),
        }
    }
}

fn missing(error: &EngineError) -> bool {
    error.status() == Some(404) && error.kind() == Some("index_not_found_exception")
}

// Core reads and delete-by-query accept multi-index expressions. Laravel targets one model index.
fn literal_index(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 255
        || matches!(name, "." | "..")
        || name.starts_with(['-', '+', '_'])
        || name
            .chars()
            .any(|c| c.is_uppercase() || c.is_whitespace() || c.is_control())
        || name.contains(['*', '?', ',', '#', ':', '/', '\\', '<', '>', '|', '"'])
    {
        return Err(invalid(format!(
            "Sigmie requires one literal lowercase index name, got {name:?}"
        )));
    }
    Ok(())
}

fn check_index(index: &Index) -> Result<()> {
    literal_index(&index.name)?;
    if index.dimensions == Some(0) {
        return Err(invalid("Sigmie embedding dimensions must be positive."));
    }
    if !matches!(index.key_kind, Kind::Integer | Kind::Id | Kind::Text) {
        return Err(invalid(format!(
            "Sigmie does not support a {:?} model key",
            index.key_kind
        )));
    }
    Ok(())
}

fn key_id(index: &Index, key: &Value) -> Result<String> {
    match (index.key_kind, key) {
        (Kind::Integer, Value::Number(number)) if number.is_i64() => Ok(number.to_string()),
        (Kind::Id | Kind::Text, Value::String(id)) if !id.is_empty() && id.len() <= 512 => Ok(id.clone()),
        _ => Err(invalid(format!(
            "Invalid {:?} key for {}.{}. Integer keys must fit i64. Text keys must be 1 to 512 bytes.",
            index.key_kind, index.name, index.key
        ))),
    }
}

fn replacement(index: &Index, document: &Document) -> Result<BulkOperation> {
    replacement_fields(index, &document.key, &document.fields)
}

fn replacement_fields(index: &Index, key: &Value, fields: &Map<String, Value>) -> Result<BulkOperation> {
    let id = key_id(index, key)?;
    let mut fields = fields.clone();
    if let Some(dimensions) = index.dimensions {
        match fields.get(EMBEDDING_COLUMN) {
            None => {}
            Some(Value::Null) => {
                fields.remove(EMBEDDING_COLUMN);
            }
            Some(vector) => {
                let values = vector
                    .as_array()
                    .ok_or_else(|| invalid("Expected an array of embedding components."))?;
                if values.len() != dimensions as usize
                    || values.iter().any(|v| v.as_f64().is_none_or(|n| !n.is_finite()))
                    || values.iter().all(|v| v.as_f64() == Some(0.0))
                {
                    return Err(invalid(
                        "Expected a finite nonzero embedding with the model's declared dimensions.",
                    ));
                }
            }
        }
    }

    fields.insert(index.key.to_owned(), key.clone());
    Ok(BulkOperation::Index {
        id: Some(id),
        source: Value::Object(fields),
    })
}

fn mapping(index: &Index, engine: Backend) -> Value {
    let mut properties = Map::new();
    for field in index.fields {
        let mut mapped = match field.text {
            Some(Text::Contains | Text::Prefix) => json!({"type": "wildcard"}),
            Some(Text::FullText) => json!({"type": "text"}),
            None => json!({"type": scalar_mapping(field.kind)}),
        };
        if field.text.is_some() && (field.filter || field.sort || field.name == index.key) {
            let exact = if field.name == index.key {
                scalar_mapping(index.key_kind)
            } else {
                "keyword"
            };
            mapped["fields"] = json!({"exact": {"type": exact}});
        }
        properties.insert(field.name.into(), mapped);
    }
    properties
        .entry(index.key.to_owned())
        .or_insert_with(|| json!({"type": scalar_mapping(index.key_kind)}));
    if let Some(dimensions) = index.dimensions {
        // Exact cosine search scans the filtered candidates and counts every match.
        properties.insert(
            EMBEDDING_COLUMN.into(),
            json!({"type": "dense_vector", "dims": dimensions, "index": false}),
        );
    }
    let properties = Properties::from_raw(&Value::Object(properties)).to_raw_for(engine);
    json!({"dynamic": "strict", "properties": properties})
}

fn scalar_mapping(kind: Kind) -> &'static str {
    match kind {
        Kind::Text | Kind::Id => "keyword",
        Kind::Integer | Kind::Timestamp | Kind::Date => "long",
        Kind::Float => "double",
        Kind::Bool => "boolean",
    }
}

fn bad_response(message: &'static str) -> laravel::Error {
    backend(EngineError::InvalidResponse(message))
}

fn raw_hits(raw: &Value) -> Result<&[Value]> {
    raw["hits"]["hits"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| bad_response("expected a search hits array"))
}

fn hit_key<'a>(index: &Index, hit: &'a Value) -> Result<&'a Value> {
    let key = &hit["_source"][index.key];
    let id = key_id(index, key).map_err(|_| bad_response("search hit contains an invalid model key"))?;
    if hit["_id"].as_str() != Some(&id) {
        return Err(bad_response("search hit ID differs from its stored model key"));
    }
    Ok(key)
}

// Laravel's database engine uses a 1,000-result pool and weight / (60 + rank).
const FUSION_WINDOW: usize = 1000;

fn validate_hybrid_weights(weights: &[f64]) -> Result<()> {
    if weights.iter().any(|w| !w.is_finite() || *w < 0.0) || !weights.iter().map(|w| w / 61.0).sum::<f64>().is_finite()
    {
        return Err(invalid("Hybrid search weights must be finite and non-negative."));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn plan_hybrid(
    index: &Index,
    terms: &str,
    filters: &[Filter],
    sort: &[Sort],
    options: &Map<String, Value>,
    engine: Backend,
    vector: &Vector,
    min_similarity: Option<f64>,
    text_weight: f64,
    semantic_weight: f64,
) -> Result<(Vec<Value>, Vec<f64>)> {
    validate_hybrid_weights(&[text_weight, semantic_weight])?;
    if !sort.is_empty() {
        return Err(invalid(
            "Hybrid search ranks by relevance and does not support custom sorting.",
        ));
    }
    let semantic = build_request(
        index,
        terms,
        filters,
        sort,
        0,
        Some(FUSION_WINDOW as u64),
        options,
        engine,
        Some((vector, min_similarity)),
    )?;
    if terms.trim().is_empty() {
        return Ok((vec![semantic], vec![semantic_weight]));
    }
    let text = build_request(
        index,
        terms,
        filters,
        sort,
        0,
        Some(FUSION_WINDOW as u64),
        options,
        engine,
        None,
    )?;
    Ok((vec![text, semantic], vec![text_weight, semantic_weight]))
}

fn fused(index: &Index, search: &Search, responses: Vec<SearchResponse>, weights: &[f64]) -> Result<Hits> {
    fused_hits(index, search.offset, search.limit, responses, weights)
}

fn fused_hits(
    index: &Index,
    offset: u64,
    limit: Option<u64>,
    responses: Vec<SearchResponse>,
    weights: &[f64],
) -> Result<Hits> {
    if responses.len() != weights.len() {
        return Err(bad_response("hybrid search response count differed from request"));
    }
    validate_hybrid_weights(weights)?;
    let leg_capped = responses.iter().any(|response| {
        response
            .total()
            .is_some_and(|total| total.value > FUSION_WINDOW as u64 || total.relation.as_deref() == Some("gte"))
    });
    let rankings = responses
        .into_iter()
        .map(|response| {
            let hits = raw_hits(response.raw())?;
            for hit in hits {
                hit_key(index, hit)?;
            }
            Ok(hits.to_vec())
        })
        .collect::<Result<Vec<_>>>()?;
    let mut ranked = reciprocal_rank_fusion(&rankings, weights, 60, FUSION_WINDOW * 2);
    if ranked
        .iter()
        .any(|hit| !hit["_score"].as_f64().is_some_and(f64::is_finite))
    {
        return Err(invalid("Hybrid search weights produced a non-finite score."));
    }
    // Break equal scores by the typed key, just as a regular paginated query does.
    ranked.sort_by(|a, b| {
        let score = |hit: &Value| hit["_score"].as_f64().unwrap_or(f64::NEG_INFINITY);
        score(b).total_cmp(&score(a)).then_with(|| {
            let (a, b) = (&a["_source"][index.key], &b["_source"][index.key]);
            match index.key_kind {
                Kind::Integer => b.as_i64().cmp(&a.as_i64()),
                _ => b.as_str().cmp(&a.as_str()),
            }
        })
    });
    let truncated = leg_capped || ranked.len() > FUSION_WINDOW;
    ranked.truncate(FUSION_WINDOW);
    let total = ranked.len() as u64;
    let relation = if truncated { "gte" } else { "eq" };
    let offset = usize::try_from(offset).unwrap_or(usize::MAX);
    let size = usize::try_from(limit.unwrap_or(1000)).unwrap_or(usize::MAX);
    let hits: Vec<_> = ranked.into_iter().skip(offset).take(size).collect();
    let keys = hits.iter().map(|hit| hit["_source"][index.key].clone()).collect();
    Ok(Hits::new(keys, total).raw(json!({"hits": {"total": {"value": total, "relation": relation}, "hits": hits}})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_hits_keep_the_model_key_type_and_identity() {
        let mut index = Index {
            name: "books".into(),
            model: "Book",
            key: "code",
            key_kind: Kind::Text,
            fields: &[],
            dimensions: None,
        };
        let text = json!({"_id": "00042", "_source": {"code": "00042"}});
        assert_eq!(hit_key(&index, &text).unwrap(), "00042");
        index.key_kind = Kind::Id;
        let uuid = "00000000-0000-4000-8000-000000000042";
        let hit = json!({"_id": uuid, "_source": {"code": uuid}});
        assert_eq!(hit_key(&index, &hit).unwrap(), uuid);

        index.key_kind = Kind::Integer;
        let number = json!({"_id": "9223372036854775807", "_source": {"code": i64::MAX}});
        assert_eq!(hit_key(&index, &number).unwrap(), i64::MAX);
        assert!(hit_key(&index, &text).is_err());
        assert!(key_id(&index, &json!(u64::MAX)).is_err());

        let mismatched = json!({"_id": "43", "_source": {"code": 42}});
        assert!(hit_key(&index, &mismatched).is_err());
    }

    #[test]
    fn model_operations_require_one_literal_index_name() {
        for name in ["", "_all", "prod*", "one,two", "-books", "books:archive", ".."] {
            assert!(literal_index(name).is_err(), "{name:?}");
        }
        assert!(literal_index("staging_books").is_ok());
    }

    const RECIPE_FIELDS: &[laravel::search::Field] = &[laravel::search::Field {
        name: "title",
        kind: Kind::Text,
        optional: false,
        text: Some(Text::FullText),
        weight: 1,
        filter: false,
        sort: false,
    }];

    const SEARCHABLE_SKU_FIELDS: &[laravel::search::Field] = &[laravel::search::Field {
        name: "sku",
        kind: Kind::Text,
        optional: false,
        text: Some(Text::FullText),
        weight: 1,
        filter: false,
        sort: false,
    }];

    const PREFIX_SKU_FIELDS: &[laravel::search::Field] = &[laravel::search::Field {
        name: "sku",
        kind: Kind::Text,
        optional: false,
        text: Some(Text::Prefix),
        weight: 1,
        filter: false,
        sort: false,
    }];

    fn recipe_index() -> Index {
        Index {
            name: "recipes".into(),
            model: "Recipe",
            key: "id",
            key_kind: Kind::Integer,
            fields: RECIPE_FIELDS,
            dimensions: Some(3),
        }
    }

    fn decode_response(ids: impl IntoIterator<Item = i64>, total: u64, relation: &str) -> SearchResponse {
        let hits: Vec<_> = ids
            .into_iter()
            .map(|id| json!({"_id": id.to_string(), "_score": 1.0, "_source": {"id": id}}))
            .collect();
        SearchResponse::decode(
            200,
            json!({
                "hits": {
                    "total": {"value": total, "relation": relation},
                    "hits": hits,
                }
            }),
        )
        .unwrap()
    }

    #[test]
    fn hybrid_validation_rejects_bad_weights_and_custom_sort() {
        use crate::SearchError;
        use laravel::http::StatusCode;

        let index = recipe_index();
        let vector = Vector::from(vec![1.0, 0.0, 0.0]);
        let options = Map::new();

        for (text_w, sem_w) in [
            (f64::NAN, 1.0),
            (1.0, f64::NAN),
            (f64::INFINITY, 1.0),
            (1.0, f64::NEG_INFINITY),
            (-0.1, 1.0),
            (1.0, -1.0),
        ] {
            for terms in ["pasta", "   "] {
                let error = plan_hybrid(
                    &index,
                    terms,
                    &[],
                    &[],
                    &options,
                    Backend::Elasticsearch,
                    &vector,
                    None,
                    text_w,
                    sem_w,
                )
                .unwrap_err();
                assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
                assert!(matches!(
                    error.downcast_ref::<SearchError>(),
                    Some(SearchError::InvalidInput(_))
                ));
            }
            let error = fused_hits(
                &index,
                0,
                Some(10),
                vec![decode_response([1], 1, "eq"), decode_response([1], 1, "eq")],
                &[text_w, sem_w],
            )
            .unwrap_err();
            assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert!(matches!(
                error.downcast_ref::<SearchError>(),
                Some(SearchError::InvalidInput(_))
            ));
        }

        let sort = vec![Sort {
            field: "id".into(),
            descending: false,
        }];
        let error = plan_hybrid(
            &index,
            "pasta",
            &[],
            &sort,
            &options,
            Backend::Elasticsearch,
            &vector,
            None,
            1.0,
            1.0,
        )
        .unwrap_err();
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(matches!(
            error.downcast_ref::<SearchError>(),
            Some(SearchError::InvalidInput(_))
        ));
    }

    #[test]
    fn hybrid_with_blank_terms_skips_text_leg() {
        let index = recipe_index();
        let vector = Vector::from(vec![1.0, 0.0, 0.0]);
        let options = Map::new();

        for blank in ["", "   \t\n"] {
            let (bodies, weights) = plan_hybrid(
                &index,
                blank,
                &[],
                &[],
                &options,
                Backend::Elasticsearch,
                &vector,
                Some(0.7),
                1.0,
                2.0,
            )
            .unwrap();
            assert_eq!(bodies.len(), 1);
            assert_eq!(weights, vec![2.0]);
            assert!(bodies[0]["query"].get("function_score").is_some());
            assert_eq!(bodies[0]["from"], json!(0));
            assert_eq!(bodies[0]["size"], json!(FUSION_WINDOW));
            assert_eq!(bodies[0]["sort"], json!([{"_score": "desc"}, {"id": "desc"}]));
        }

        let (bodies, weights) = plan_hybrid(
            &index,
            "pasta",
            &[],
            &[],
            &options,
            Backend::Elasticsearch,
            &vector,
            Some(0.7),
            1.0,
            2.0,
        )
        .unwrap();
        assert_eq!(bodies.len(), 2);
        assert_eq!(weights, vec![1.0, 2.0]);
        assert!(bodies[0]["query"].get("bool").is_some());
        assert!(bodies[1]["query"].get("function_score").is_some());
        for body in &bodies {
            assert_eq!(body["from"], json!(0));
            assert_eq!(body["size"], json!(FUSION_WINDOW));
            assert_eq!(body["sort"], json!([{"_score": "desc"}, {"id": "desc"}]));
        }
    }

    #[test]
    fn hybrid_fusion_reports_gte_relation_when_capped_and_eq_otherwise() {
        let index = recipe_index();

        let exact = fused_hits(
            &index,
            0,
            Some(10),
            vec![decode_response([1, 2], 2, "eq"), decode_response([2, 3], 2, "eq")],
            &[1.0, 1.0],
        )
        .unwrap();
        assert_eq!(exact.total, 3);
        assert_eq!(exact.raw["hits"]["total"], json!({"value": 3, "relation": "eq"}));

        let union_capped = fused_hits(
            &index,
            0,
            Some(5),
            vec![
                decode_response(1..=600, 600, "eq"),
                decode_response(601..=1200, 600, "eq"),
            ],
            &[1.0, 1.0],
        )
        .unwrap();
        assert_eq!(union_capped.total, FUSION_WINDOW as u64);
        assert_eq!(union_capped.keys.len(), 5);
        assert_eq!(
            union_capped.raw["hits"]["total"],
            json!({"value": FUSION_WINDOW, "relation": "gte"})
        );

        let leg_total_capped = fused_hits(
            &index,
            0,
            Some(10),
            vec![decode_response([1, 2], 1500, "eq"), decode_response([2], 1, "eq")],
            &[1.0, 1.0],
        )
        .unwrap();
        assert_eq!(leg_total_capped.total, 2);
        assert_eq!(
            leg_total_capped.raw["hits"]["total"],
            json!({"value": 2, "relation": "gte"})
        );

        let leg_relation_capped =
            fused_hits(&index, 0, Some(10), vec![decode_response([1], 100, "gte")], &[1.0]).unwrap();
        assert_eq!(
            leg_relation_capped.raw["hits"]["total"],
            json!({"value": 1, "relation": "gte"})
        );
    }

    #[test]
    fn mapping_preserves_explicit_text_mapping_for_searchable_key() {
        let full_text = Index {
            name: "products".into(),
            model: "Product",
            key: "sku",
            key_kind: Kind::Text,
            fields: SEARCHABLE_SKU_FIELDS,
            dimensions: None,
        };
        let mapped = mapping(&full_text, Backend::Elasticsearch);
        assert_eq!(mapped["properties"]["sku"]["type"], json!("text"));
        assert_eq!(mapped["properties"]["sku"]["fields"]["exact"]["type"], json!("keyword"));

        let prefix = Index {
            name: "products".into(),
            model: "Product",
            key: "sku",
            key_kind: Kind::Text,
            fields: PREFIX_SKU_FIELDS,
            dimensions: None,
        };
        let mapped = mapping(&prefix, Backend::Elasticsearch);
        assert_eq!(mapped["properties"]["sku"]["type"], json!("wildcard"));
        assert_eq!(mapped["properties"]["sku"]["fields"]["exact"]["type"], json!("keyword"));

        let plain = recipe_index();
        let mapped = mapping(&plain, Backend::Elasticsearch);
        assert_eq!(mapped["properties"]["id"]["type"], json!("long"));
    }

    #[test]
    fn upsert_allows_and_strips_null_embedding_with_declared_dimensions() {
        use crate::SearchError;
        use laravel::http::StatusCode;

        let index = recipe_index();

        let mut null_embedding = Map::new();
        null_embedding.insert("title".into(), json!("Blank row"));
        null_embedding.insert(EMBEDDING_COLUMN.into(), Value::Null);
        let BulkOperation::Index { id, source } = replacement_fields(&index, &json!(1), &null_embedding).unwrap()
        else {
            panic!("expected index operation");
        };
        assert_eq!(id.as_deref(), Some("1"));
        assert!(source.get(EMBEDDING_COLUMN).is_none());
        assert_eq!(source["id"], json!(1));
        assert_eq!(source["title"], json!("Blank row"));

        let mut valid_embedding = Map::new();
        valid_embedding.insert("title".into(), json!("Pasta"));
        valid_embedding.insert(EMBEDDING_COLUMN.into(), json!([1.0, 0.0, 0.0]));
        let BulkOperation::Index { source, .. } = replacement_fields(&index, &json!(2), &valid_embedding).unwrap()
        else {
            panic!("expected index operation");
        };
        assert_eq!(source[EMBEDDING_COLUMN], json!([1.0, 0.0, 0.0]));

        for bad in [json!("not-an-array"), json!([1.0, 0.0]), json!([0.0, 0.0, 0.0])] {
            let mut fields = Map::new();
            fields.insert(EMBEDDING_COLUMN.into(), bad);
            let error = replacement_fields(&index, &json!(3), &fields).unwrap_err();
            assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
            assert!(matches!(
                error.downcast_ref::<SearchError>(),
                Some(SearchError::InvalidInput(_))
            ));
        }
    }
}
