use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::collection::Refresh;
use super::response::{Error, failed_shards, object, response_value};
use super::transport::{Body, Client, push_line, require_target, segment, target};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceFilter {
    pub includes: Vec<String>,
    pub excludes: Vec<String>,
}

impl SourceFilter {
    pub(crate) fn raw(&self) -> Option<Value> {
        let mut filter = serde_json::Map::new();
        if !self.includes.is_empty() {
            filter.insert("includes".into(), json!(self.includes));
        }
        if !self.excludes.is_empty() {
            filter.insert("excludes".into(), json!(self.excludes));
        }
        (!filter.is_empty()).then_some(Value::Object(filter))
    }
}

/// A JSON source and its optional engine-assigned identity.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    pub id: Option<String>,
    pub index: Option<String>,
    pub source: Value,
}

impl Document {
    /// Create a document from a JSON source. Write operations require an object.
    #[must_use]
    pub fn new(source: Value) -> Self {
        Self {
            id: None,
            index: None,
            source,
        }
    }

    /// Serialize a Serde model into a document's source.
    ///
    /// Use [`Self::with_id`] to assign the engine ID separately.
    ///
    /// # Errors
    ///
    /// Returns [`Error::DocumentSerialization`] if the model fails to serialize,
    /// or [`Error::InvalidDocumentSource`] if it serializes to a non-object.
    pub fn from_model(model: impl Serialize) -> Result<Self, Error> {
        let source = serde_json::to_value(model).map_err(Error::DocumentSerialization)?;
        if !source.is_object() {
            return Err(Error::InvalidDocumentSource);
        }
        Ok(Self::new(source))
    }

    /// Deserialize the source into a Serde model, which may borrow from the source.
    ///
    /// # Errors
    ///
    /// Returns [`Error::DocumentDeserialization`] if the source cannot be read as `T`.
    pub fn deserialize<'de, T: Deserialize<'de>>(&'de self) -> Result<T, Error> {
        T::deserialize(&self.source).map_err(Error::DocumentDeserialization)
    }

    /// Assign the document ID used by the engine.
    #[must_use = "with_id returns the document with the new ID"]
    pub fn with_id(mut self, id: impl Into<String>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Find a source value by its key or dotted path.
    pub fn get(&self, path: &str) -> Option<&Value> {
        response_value(&self.source, path)
    }

    /// Collect a dotted path across arrays of objects, flattening array leaves one level.
    /// Literal dotted keys take precedence and object leaves retain their JSON shape.
    pub fn values_at(&self, path: &str) -> Vec<&Value> {
        let matches = if path.is_empty() {
            vec![&self.source]
        } else {
            crate::source::source_values(&self.source, path)
        };
        matches
            .into_iter()
            .filter(|value| !value.is_null())
            .flat_map(|value| {
                value
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| std::slice::from_ref(value))
            })
            .collect()
    }

    /// Serialize the document with the identity assigned by the engine.
    pub fn to_raw(&self) -> Value {
        let mut raw = json!({"_id":self.id, "_source":self.source});
        if let Some(index) = &self.index {
            raw["_index"] = json!(index);
        }
        raw
    }

    pub fn from_raw(raw: &Value) -> Result<Self, Error> {
        if !raw.is_object() {
            return Err(Error::InvalidResponse("expected a document object"));
        }
        let source = match &raw["_source"] {
            Value::Null => json!({}),
            source @ Value::Object(_) => source.clone(),
            _ => return Err(Error::InvalidResponse("expected a document source object")),
        };
        Ok(Self {
            id: raw["_id"].as_str().map(str::to_owned),
            index: raw["_index"].as_str().map(str::to_owned),
            source,
        })
    }
}

/// A document's optimistic concurrency token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    pub sequence_number: u64,
    pub primary_term: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum BulkOperation {
    Create {
        id: Option<String>,
        source: Value,
    },
    Index {
        id: Option<String>,
        source: Value,
    },
    Update {
        id: String,
        body: Value,
        revision: Option<Revision>,
    },
    Delete {
        id: String,
    },
}

impl BulkOperation {
    pub fn upsert(id: impl Into<String>, source: Value) -> Self {
        Self::Update {
            id: id.into(),
            body: json!({ "doc": source, "doc_as_upsert": true }),
            revision: None,
        }
    }

    fn action(&self) -> &'static str {
        match self {
            Self::Create { .. } => "create",
            Self::Index { .. } => "index",
            Self::Update { .. } => "update",
            Self::Delete { .. } => "delete",
        }
    }

    fn encode(&self) -> Result<String, Error> {
        let (id, body, revision) = match self {
            Self::Create { id, source } | Self::Index { id, source } => (id.as_deref(), Some(source), None),
            Self::Update { id, body, revision } => (Some(id.as_str()), Some(body), revision.as_ref()),
            Self::Delete { id } => (Some(id.as_str()), None, None),
        };
        if id.is_some_and(str::is_empty) {
            return Err(Error::InvalidInput("document ID must be nonempty"));
        }

        let mut metadata = json!({});
        if let Some(id) = id {
            metadata["_id"] = json!(id);
        }
        if let Some(revision) = revision {
            metadata["if_seq_no"] = json!(revision.sequence_number);
            metadata["if_primary_term"] = json!(revision.primary_term);
        }

        let mut lines = String::new();
        push_line(&mut lines, &json!({ (self.action()): metadata }));
        if let Some(body) = body {
            object(body)?;
            push_line(&mut lines, body);
        }
        Ok(lines)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct BulkItem {
    pub action: String,
    pub status: u16,
    pub id: Option<String>,
    pub index: Option<String>,
    pub result: Option<String>,
    pub error: Value,
    pub raw: Value,
}

impl BulkItem {
    pub fn failed(&self) -> bool {
        !self.error.is_null() || (self.status >= 400 && self.action != "delete") || failed_shards(&self.raw)
    }

    fn decode(action: &str, item: &Value) -> Result<Self, Error> {
        let raw = &item[action];
        let error = raw["error"].clone();
        let status = raw["status"]
            .as_u64()
            .and_then(|status| u16::try_from(status).ok())
            .or_else(|| (!error.is_null()).then_some(0))
            .ok_or(Error::InvalidResponse(
                "expected a bulk item with matching action and status or error",
            ))?;

        Ok(Self {
            action: action.to_owned(),
            status,
            id: raw["_id"].as_str().map(str::to_owned),
            index: raw["_index"].as_str().map(str::to_owned),
            result: raw["result"].as_str().map(str::to_owned),
            error,
            raw: raw.clone(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BulkResponse {
    pub items: Vec<BulkItem>,
}

impl BulkResponse {
    pub fn failures(&self) -> impl Iterator<Item = &BulkItem> {
        self.items.iter().filter(|item| item.failed())
    }

    pub(super) fn interrupted(self, cause: Error) -> Error {
        if self.items.is_empty() {
            return cause;
        }
        Error::BulkInterrupted {
            partial: Box::new(self),
            cause: Box::new(cause),
        }
    }
}

const BULK_TARGET_BYTES: usize = 5 * 1024 * 1024;

impl Client {
    pub async fn bulk(
        &self,
        index: &str,
        operations: &[BulkOperation],
        refresh: Refresh,
        require_alias: bool,
    ) -> Result<BulkResponse, Error> {
        require_target(index)?;
        let path = target(index, "_bulk")?;
        let lines = operations
            .iter()
            .map(BulkOperation::encode)
            .collect::<Result<Vec<_>, _>>()?;
        let mut query = vec![("refresh", refresh.parameter())];
        if require_alias {
            query.push(("require_alias", "true"));
        }

        let mut result = BulkResponse::default();
        let mut batches = Vec::new();
        let (mut start, mut bytes) = (0, 0);
        for (position, line) in lines.iter().enumerate() {
            if position > start && bytes + line.len() > BULK_TARGET_BYTES {
                batches.push(start..position);
                start = position;
                bytes = 0;
            }
            bytes += line.len();
        }
        if start < lines.len() {
            batches.push(start..lines.len());
        }

        let mut pending = batches.into_iter().rev().collect::<Vec<_>>();
        while let Some(batch) = pending.pop() {
            let response = self
                .send(Method::POST, &path, &query, Body::Ndjson(lines[batch.clone()].concat()))
                .await;

            let response = match response {
                Err(error) if error.status() == Some(413) && batch.len() > 1 => {
                    let middle = batch.start + batch.len() / 2;
                    pending.push(middle..batch.end);
                    pending.push(batch.start..middle);
                    continue;
                }
                Err(error) => return Err(result.interrupted(error)),
                Ok(response) => response,
            };
            let items = response.json["items"]
                .as_array()
                .filter(|items| items.len() == batch.len());
            let Some(items) = items else {
                let error = if response.json["errors"] == true {
                    response.into_error()
                } else {
                    Error::InvalidResponse("bulk item count differs from request")
                };
                return Err(result.interrupted(error));
            };
            for (operation, item) in operations[batch].iter().zip(items) {
                match BulkItem::decode(operation.action(), item) {
                    Ok(mut item) => {
                        if let Some(redactions) = response.signing_redactions.as_ref().filter(|_| item.failed()) {
                            redactions.apply(&mut item.raw);
                            item.error = item.raw["error"].clone();
                            for text in [&mut item.id, &mut item.index, &mut item.result].into_iter().flatten() {
                                redactions.text(text);
                            }
                        }
                        result.items.push(item);
                    }
                    Err(error) => return Err(result.interrupted(error)),
                }
            }
        }

        if result.failures().next().is_some() {
            return Err(Error::Bulk(Box::new(result)));
        }
        Ok(result)
    }

    pub async fn get_document(&self, index: &str, id: &str) -> Result<Option<Document>, Error> {
        Ok(self.get_documents(index, &[id], &SourceFilter::default()).await?.pop())
    }

    pub async fn get_documents(
        &self,
        index: &str,
        ids: &[&str],
        filter: &SourceFilter,
    ) -> Result<Vec<Document>, Error> {
        require_target(index)?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let filter = filter.raw();
        let docs = ids
            .iter()
            .map(|id| match &filter {
                Some(filter) => json!({ "_id": id, "_source": filter }),
                None => json!({ "_id": id }),
            })
            .collect::<Vec<_>>();
        self.multi_get(index, &json!({ "docs": docs }), None).await
    }

    /// Execute a multi-get body. Leaving realtime unset uses the engine default.
    pub async fn multi_get(&self, index: &str, body: &Value, realtime: Option<bool>) -> Result<Vec<Document>, Error> {
        require_target(index)?;
        object(body)?;
        let query = realtime.map(|enabled| [("realtime", if enabled { "true" } else { "false" })]);
        let response = self
            .send(
                Method::POST,
                &target(index, "_mget")?,
                query.as_ref().map_or(&[], |query| &query[..]),
                Body::Json(body),
            )
            .await?;
        let docs = response.json["docs"]
            .as_array()
            .ok_or(Error::InvalidResponse("expected a multi-get documents array"))?;
        let mut found = Vec::new();
        for doc in docs {
            if !doc["error"].is_null() {
                return Err(response.multi_get_item_error(doc));
            }
            if doc["found"]
                .as_bool()
                .unwrap_or(!doc["_source"].is_null() || !doc["fields"].is_null())
            {
                found.push(Document::from_raw(doc)?);
            }
        }
        Ok(found)
    }

    pub async fn document_exists(&self, index: &str, id: &str) -> Result<bool, Error> {
        if matches!(id, "." | "..") {
            return Ok(self.get_document(index, id).await?.is_some());
        }
        self.exists(&document_path(index, id)?).await
    }

    /// Run an update with a partial document, script, or explicit upsert body.
    pub async fn update_document(&self, index: &str, id: &str, body: &Value, refresh: Refresh) -> Result<Value, Error> {
        object(body)?;
        if matches!(id, "." | "..") {
            let response = self
                .bulk(
                    index,
                    &[BulkOperation::Update {
                        id: id.into(),
                        body: body.clone(),
                        revision: None,
                    }],
                    refresh,
                    false,
                )
                .await?;
            let mut raw = response
                .items
                .into_iter()
                .next()
                .expect("one bulk operation returns one item")
                .raw;
            raw.as_object_mut().expect("a bulk item is an object").remove("status");
            return Ok(raw);
        }

        let path = format!("/{}/_update/{}", segment(index, false)?, segment(id, false)?);
        let response = self
            .send(
                Method::POST,
                &path,
                &[("format", "json"), ("refresh", refresh.parameter())],
                Body::Json(body),
            )
            .await?;
        if failed_shards(&response.json) {
            return Err(response.into_error());
        }
        Ok(response.json)
    }

    pub async fn delete_document(&self, index: &str, id: &str, refresh: Refresh) -> Result<bool, Error> {
        if matches!(id, "." | "..") {
            let response = self
                .bulk(index, &[BulkOperation::Delete { id: id.to_owned() }], refresh, false)
                .await?;
            return Ok(response.items[0].result.as_deref() == Some("deleted"));
        }

        let response = self
            .exchange(
                Method::DELETE,
                &document_path(index, id)?,
                &[("refresh", refresh.parameter())],
                Body::Empty,
            )
            .await?;
        if response.status == 404 && response.json["result"] == "not_found" {
            return Ok(false);
        }
        response.check()?;
        if failed_shards(&response.json) {
            return Err(response.into_error());
        }
        Ok(response.json["result"] == "deleted")
    }
}

fn document_path(index: &str, id: &str) -> Result<String, Error> {
    Ok(format!("/{}/_doc/{}", segment(index, false)?, segment(id, false)?))
}
