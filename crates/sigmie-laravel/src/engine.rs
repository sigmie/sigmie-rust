use std::sync::Arc;

use laravel::Result;
use laravel::search::{Document, EMBEDDING_COLUMN, Engine, Hits, Index, Kind, Ranking, Search, Text};
use serde_json::{Map, Value, json};
use sigmie::Sigmie;
use sigmie::engine::{
    BulkOperation, Client, Engine as Backend, Error as EngineError, MultiSearchRequest, Refresh, SearchResponse,
};
use sigmie::search::Properties;
use sigmie::semantic::reciprocal_rank_fusion;

use crate::error::{backend, invalid};
use crate::query::request;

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
                let mut text = request(index, search, client.engine(), None)?;
                let mut semantic = request(index, search, client.engine(), Some((vector, *min_similarity)))?;
                for body in [&mut text, &mut semantic] {
                    body["from"] = json!(0);
                    body["size"] = json!(FUSION_WINDOW);
                }
                let requests = [text, semantic].map(|body| MultiSearchRequest::new(&index.name, body));
                let responses = match client.multi_search(&requests).await {
                    Ok(responses) => responses,
                    Err(error) if missing(&error) => return Ok(Hits::new(Vec::new(), 0)),
                    Err(error) => return Err(backend(error)),
                };
                return fused(index, search, responses, [*text_weight, *semantic_weight]);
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
    let id = key_id(index, &document.key)?;
    if let (Some(dimensions), Some(vector)) = (index.dimensions, document.fields.get(EMBEDDING_COLUMN)) {
        let values = vector
            .as_array()
            .ok_or_else(|| invalid("Expected an array of embedding components."))?;
        if values.len() != dimensions as usize
            || values.iter().any(|v| v.as_f64().is_none())
            || values.iter().all(|v| v.as_f64() == Some(0.0))
        {
            return Err(invalid(
                "Expected a finite nonzero embedding with the model's declared dimensions.",
            ));
        }
    }

    let mut fields = document.fields.clone();
    fields.insert(index.key.to_owned(), document.key.clone());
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
        if field.text.is_some() && (field.filter || field.sort) {
            mapped["fields"] = json!({"exact": {"type": "keyword"}});
        }
        properties.insert(field.name.into(), mapped);
    }
    properties.insert(index.key.into(), json!({"type": scalar_mapping(index.key_kind)}));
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

fn fused(index: &Index, search: &Search, responses: Vec<SearchResponse>, weights: [f64; 2]) -> Result<Hits> {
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
    let mut ranked = reciprocal_rank_fusion(&rankings, &weights, 60, FUSION_WINDOW * 2);
    // Break equal scores by the typed key, just as a regular paginated query does.
    ranked.sort_by(|a, b| {
        let score = |hit: &Value| hit["_score"].as_f64().expect("fusion produces numeric scores");
        score(b).total_cmp(&score(a)).then_with(|| {
            let (a, b) = (&a["_source"][index.key], &b["_source"][index.key]);
            match index.key_kind {
                Kind::Integer => b.as_i64().cmp(&a.as_i64()),
                _ => b.as_str().cmp(&a.as_str()),
            }
        })
    });
    ranked.truncate(FUSION_WINDOW);
    let total = ranked.len() as u64;
    let offset = usize::try_from(search.offset).unwrap_or(usize::MAX);
    let size = usize::try_from(search.limit.unwrap_or(1000)).unwrap_or(usize::MAX);
    let hits: Vec<_> = ranked.into_iter().skip(offset).take(size).collect();
    let keys = hits.iter().map(|hit| hit["_source"][index.key].clone()).collect();
    Ok(Hits::new(keys, total).raw(json!({"hits": {"total": {"value": total, "relation": "eq"}, "hits": hits}})))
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
}
