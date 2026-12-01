use std::ops::ControlFlow;

use serde_json::{Value, json};

use super::document::{BulkOperation, BulkResponse, Document, SourceFilter};
use super::response::{Error, object};
use super::transport::{Client, Engine, require_target};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Refresh {
    #[default]
    None,
    Immediate,
    WaitFor,
}

impl Refresh {
    pub(super) fn parameter(self) -> &'static str {
        match self {
            Self::None => "false",
            Self::Immediate => "true",
            Self::WaitFor => "wait_for",
        }
    }
}

/// A collection of documents stored under an index or alias.
#[derive(Clone)]
pub struct Collection {
    client: Client,
    index: String,
    refresh: Refresh,
    require_alias: bool,
    source: SourceFilter,
    sample_filters: Vec<Value>,
}

impl Client {
    pub fn collection(&self, index: impl Into<String>) -> Collection {
        Collection {
            client: self.clone(),
            index: index.into(),
            refresh: Refresh::None,
            require_alias: false,
            source: SourceFilter::default(),
            sample_filters: Vec::new(),
        }
    }
}

impl Collection {
    pub fn with_refresh(mut self, refresh: Refresh) -> Self {
        self.refresh = refresh;
        self
    }

    pub fn require_alias(mut self) -> Self {
        self.require_alias = true;
        self
    }

    pub fn only(mut self, fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.source.includes = fields.into_iter().map(Into::into).collect();
        self
    }

    pub fn except(mut self, fields: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.source.excludes = fields.into_iter().map(Into::into).collect();
        self
    }

    /// Scope random samples with an additional filter.
    pub fn filter_query(mut self, query: Value) -> Result<Self, Error> {
        object(&query)?;
        self.sample_filters.push(query);
        Ok(self)
    }

    pub async fn add(&self, document: Document) -> Result<Document, Error> {
        let operation = BulkOperation::Create {
            id: document.id.clone(),
            source: document.source.clone(),
        };
        self.store(document, operation).await
    }

    pub async fn replace(&self, document: Document) -> Result<Document, Error> {
        let Some(id) = document.id.clone() else {
            return self.add(document).await;
        };
        let operation = BulkOperation::Index {
            id: Some(id),
            source: document.source.clone(),
        };
        self.store(document, operation).await
    }

    async fn store(
        &self,
        mut document: Document,
        operation: BulkOperation,
    ) -> Result<Document, Error> {
        let mut response = self
            .client
            .bulk(&self.index, &[operation], self.refresh, self.require_alias)
            .await?;
        let item = response
            .items
            .pop()
            .expect("a single write returns one item");
        document.id = item.id.or(document.id);
        document.index = item.index;
        Ok(document)
    }

    /// Merge supplied fields into existing documents and create missing documents.
    pub async fn merge(&self, documents: &[Document]) -> Result<BulkResponse, Error> {
        let operations = documents
            .iter()
            .map(|document| {
                object(&document.source)?;
                Ok(match document.id.as_ref() {
                    Some(id) => BulkOperation::upsert(id, document.source.clone()),
                    None => BulkOperation::Create {
                        id: None,
                        source: document.source.clone(),
                    },
                })
            })
            .collect::<Result<Vec<_>, Error>>()?;
        self.client
            .bulk(&self.index, &operations, self.refresh, self.require_alias)
            .await
    }

    pub async fn get(&self, id: &str) -> Result<Option<Document>, Error> {
        Ok(self.get_many(&[id]).await?.pop())
    }

    pub async fn get_many(&self, ids: &[&str]) -> Result<Vec<Document>, Error> {
        self.client
            .get_documents(&self.index, ids, &self.source)
            .await
    }

    pub async fn has(&self, id: &str) -> Result<bool, Error> {
        self.client.document_exists(&self.index, id).await
    }

    pub async fn remove(&self, id: &str) -> Result<bool, Error> {
        if self.require_alias || matches!(id, "." | "..") {
            return self.remove_many(&[id]).await;
        }
        self.client
            .delete_document(&self.index, id, self.refresh)
            .await
    }

    pub async fn remove_many(&self, ids: &[&str]) -> Result<bool, Error> {
        let operations = ids
            .iter()
            .map(|id| BulkOperation::Delete {
                id: (*id).to_owned(),
            })
            .collect::<Vec<_>>();
        let response = self
            .client
            .bulk(&self.index, &operations, self.refresh, self.require_alias)
            .await?;
        Ok(response
            .items
            .iter()
            .all(|item| item.status < 400 && item.result.as_deref() == Some("deleted")))
    }

    pub async fn refresh(&self) -> Result<(), Error> {
        self.client.refresh(&self.index).await
    }

    pub async fn count(&self) -> Result<u64, Error> {
        require_target(&self.index)?;
        self.client.count(&self.index, None).await
    }

    pub async fn is_empty(&self) -> Result<bool, Error> {
        Ok(self.count().await? == 0)
    }

    pub async fn clear(&self) -> Result<(), Error> {
        self.refresh().await?;
        self.client
            .delete_by_query(&self.index, &json!({ "match_all": {} }), self.refresh)
            .await?;
        Ok(())
    }

    pub async fn random(&self, size: usize) -> Result<Vec<Document>, Error> {
        if size == 0 {
            return Ok(Vec::new());
        }
        require_target(&self.index)?;
        let query = if self.sample_filters.is_empty() {
            json!({ "match_all": {} })
        } else {
            json!({ "bool": { "filter": self.sample_filters } })
        };
        let mut body = json!({
            "from": 0,
            "size": size,
            "query": {
                "function_score": { "query": query, "random_score": {}, "boost_mode": "replace" }
            },
        });
        if let Some(filter) = self.source.raw() {
            body["_source"] = filter;
        }
        Ok(self
            .client
            .search(&self.index, &body)
            .await?
            .hits()?
            .into_iter()
            .map(|hit| hit.document)
            .collect())
    }

    /// Visit each document in snapshot order. Return `Break` to stop early.
    pub async fn each(
        &self,
        page_size: usize,
        on_document: impl FnMut(Document) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        self.each_in_order(page_size, false, on_document).await
    }

    pub async fn all(&self) -> Result<Vec<Document>, Error> {
        let mut documents = Vec::new();
        self.each(500, |document| {
            documents.push(document);
            ControlFlow::Continue(())
        })
        .await?;
        Ok(documents)
    }

    /// A positive limit reads the first documents. A negative limit reads the last.
    pub async fn take(&self, limit: i64) -> Result<Vec<Document>, Error> {
        let count = usize::try_from(limit.unsigned_abs()).unwrap_or(usize::MAX);
        if count == 0 {
            return Ok(Vec::new());
        }

        let descending = limit < 0;
        let mut documents = Vec::new();
        self.each_in_order(count.min(500), descending, |document| {
            documents.push(document);
            if documents.len() == count {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })
        .await?;
        if descending {
            documents.reverse();
        }
        Ok(documents)
    }

    async fn each_in_order(
        &self,
        size: usize,
        descending: bool,
        mut on_document: impl FnMut(Document) -> ControlFlow<()>,
    ) -> Result<(), Error> {
        require_target(&self.index)?;
        let order = if descending { "desc" } else { "asc" };
        let sort = match self.client.engine() {
            Engine::Elasticsearch => json!([{ "_shard_doc": order }]),
            Engine::OpenSearch => json!([{ "_doc": order }, { "_id": order }, { "_index": order }]),
        };
        let mut body = json!({ "size": size, "sort": sort, "query": { "match_all": {} } });
        if let Some(filter) = self.source.raw() {
            body["_source"] = filter;
        }
        self.client
            .scan(&self.index, &body, "1m", |hit| on_document(hit.document))
            .await
    }
}
