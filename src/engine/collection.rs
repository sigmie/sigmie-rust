mod patch;
mod write;

use crate::{
    Provider, ProviderRegistry,
    search::Properties,
    semantic::{EmbeddingProvider, SemanticField},
};
use std::{collections::HashSet, fmt, future::Future, num::NonZeroUsize, ops::ControlFlow, pin::Pin, sync::Arc};

use serde_json::{Value, json};

use super::document::{BulkOperation, Document, SourceFilter};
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

pub struct HookContext<'a> {
    pub index: &'a str,
    /// Shares the collection's connection. Collections opened here start without hooks.
    pub client: &'a Client,
    pub properties: &'a Properties,
    /// Providers configured for the current batch. Resolve by capability when a name has both.
    pub providers: &'a ProviderRegistry,
}

pub type HookFuture<'a> = Pin<Box<dyn Future<Output = Result<(), Error>> + Send + 'a>>;

/// Batch hooks run in registration order. Override the async methods to await I/O.
/// Their defaults call the synchronous methods. A failed write skips the after phase.
pub trait CollectionHook: Send + Sync {
    fn should_run(&self, _properties: &Properties) -> bool {
        true
    }
    fn before_batch(&self, _context: &HookContext<'_>) -> Result<(), Error> {
        Ok(())
    }
    fn process_batch(&self, _documents: &mut Vec<Document>, _context: &HookContext<'_>) -> Result<(), Error> {
        Ok(())
    }
    fn after_batch(&self, _documents: &[Document], _context: &HookContext<'_>) -> Result<(), Error> {
        Ok(())
    }

    fn before_batch_async<'a>(&'a self, context: &'a HookContext<'_>) -> HookFuture<'a> {
        Box::pin(async move { self.before_batch(context) })
    }

    fn process_batch_async<'a>(
        &'a self,
        documents: &'a mut Vec<Document>,
        context: &'a HookContext<'_>,
    ) -> HookFuture<'a> {
        Box::pin(async move { self.process_batch(documents, context) })
    }

    fn after_batch_async<'a>(&'a self, documents: &'a [Document], context: &'a HookContext<'_>) -> HookFuture<'a> {
        Box::pin(async move { self.after_batch(documents, context) })
    }
}

/// A collection of documents stored under an index or alias.
#[derive(Clone)]
#[must_use]
pub struct Collection {
    client: Client,
    index: String,
    refresh: Refresh,
    require_alias: bool,
    routing: Option<String>,
    source: SourceFilter,
    sample_filters: Vec<Value>,
    page_size: NonZeroUsize,
    properties: Properties,
    semantic_fields: Vec<SemanticField>,
    providers: ProviderRegistry,
    generate_embeddings: bool,
    hooks: Vec<Arc<dyn CollectionHook>>,
    hook_index: Option<String>,
}

impl fmt::Debug for Collection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Collection")
            .field("index", &self.index)
            .field("client", &self.client)
            .field("refresh", &self.refresh)
            .finish_non_exhaustive()
    }
}

impl Client {
    pub fn with_collection_hook(mut self, hook: Arc<dyn CollectionHook>) -> Self {
        self.collection_hooks.push(hook);
        self
    }

    pub fn collection(&self, index: impl Into<String>) -> Collection {
        let mut client = self.clone();
        let hooks = std::mem::take(&mut client.collection_hooks);
        Collection {
            client,
            index: index.into(),
            refresh: Refresh::None,
            require_alias: false,
            routing: None,
            source: SourceFilter::default(),
            sample_filters: Vec::new(),
            page_size: NonZeroUsize::new(500).unwrap(),
            properties: Properties::default(),
            semantic_fields: Vec::new(),
            providers: ProviderRegistry::default(),
            generate_embeddings: true,
            hooks,
            hook_index: None,
        }
    }
}

impl Collection {
    pub fn with_hook(mut self, hook: Arc<dyn CollectionHook>) -> Self {
        self.hooks.push(hook);
        self
    }

    pub fn without_hooks(mut self) -> Self {
        self.hooks.clear();
        self
    }

    pub(super) fn for_rebuild(
        mut self,
        client: &Client,
        pending: String,
        alias: &str,
        routing: Option<String>,
    ) -> Self {
        self.client = client.clone();
        self.client.collection_hooks.clear();
        self.index = pending;
        self.hook_index = Some(alias.into());
        self.require_alias = true;
        self.routing = routing;
        self
    }

    fn hook_context(&self) -> HookContext<'_> {
        HookContext {
            index: self.hook_index.as_deref().unwrap_or(&self.index),
            client: &self.client,
            properties: &self.properties,
            providers: &self.providers,
        }
    }

    async fn begin_hooks(&self, context: &HookContext<'_>) -> Result<Vec<&dyn CollectionHook>, Error> {
        let hooks: Vec<_> = self
            .hooks
            .iter()
            .filter(|h| h.should_run(&self.properties))
            .map(Arc::as_ref)
            .collect();
        for hook in &hooks {
            hook.before_batch_async(context).await?;
        }
        Ok(hooks)
    }

    pub fn with_refresh(mut self, refresh: Refresh) -> Self {
        self.refresh = refresh;
        self
    }

    pub fn require_alias(mut self) -> Self {
        self.require_alias = true;
        self
    }

    /// Supply explicit shard routing for contextual snapshot reads (such as aliases with `index_routing`).
    pub fn with_routing(mut self, routing: impl Into<String>) -> Self {
        let routing = routing.into();
        self.routing = (!routing.is_empty()).then_some(routing);
        self
    }

    pub fn with_page_size(mut self, size: NonZeroUsize) -> Self {
        self.page_size = size;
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

    pub fn with_properties(mut self, properties: Properties) -> Self {
        self.properties = properties;
        self
    }

    /// Declare vector fields and combos in dependency order.
    pub fn with_semantic_fields(mut self, fields: impl IntoIterator<Item = SemanticField>) -> Self {
        self.semantic_fields = fields.into_iter().collect();
        self
    }

    pub fn with_embedding_provider(mut self, name: impl Into<String>, provider: Arc<dyn EmbeddingProvider>) -> Self {
        self.providers.insert(name.into(), Provider::Embeddings(provider));
        self
    }

    pub(crate) fn with_providers(mut self, providers: &ProviderRegistry) -> Self {
        self.providers.overlay(providers);
        self
    }

    pub fn populate_embeddings(mut self, enabled: bool) -> Self {
        self.generate_embeddings = enabled;
        self
    }

    pub async fn get(&self, id: &str) -> Result<Option<Document>, Error> {
        Ok(self.get_many(&[id]).await?.pop())
    }

    pub async fn get_many(&self, ids: &[&str]) -> Result<Vec<Document>, Error> {
        self.client.get_documents(&self.index, ids, &self.source).await
    }

    pub async fn has(&self, id: &str) -> Result<bool, Error> {
        self.client.document_exists(&self.index, id).await
    }

    pub async fn remove(&self, id: &str) -> Result<bool, Error> {
        if self.require_alias || matches!(id, "." | "..") {
            return self.remove_many(&[id]).await;
        }
        self.client.delete_document(&self.index, id, self.refresh).await
    }

    pub async fn remove_many(&self, ids: &[&str]) -> Result<bool, Error> {
        let operations = ids
            .iter()
            .map(|id| BulkOperation::Delete { id: (*id).to_owned() })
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
        let mut visit = on_document;
        let mut scan = self.lazy(page_size).await?;
        while let Some(hit) = scan.next_hit().await? {
            if visit(hit.document).is_break() {
                break;
            }
        }
        scan.close().await
    }

    pub async fn lazy(&self, page_size: usize) -> Result<super::Scan, Error> {
        self.scan_in_order(page_size, false).await
    }

    pub async fn all(&self) -> Result<Vec<Document>, Error> {
        let mut documents = Vec::new();
        self.each(self.page_size.get(), |document| {
            documents.push(document);
            ControlFlow::Continue(())
        })
        .await?;
        Ok(documents)
    }

    /// Materialize documents by ID. Return an ordered list when IDs are missing or repeated.
    pub async fn to_array(&self) -> Result<crate::collection::Collection<Document>, Error> {
        let documents = self.all().await?;
        let mut ids = HashSet::new();
        if documents
            .iter()
            .all(|doc| doc.id.as_deref().is_some_and(|id| ids.insert(id)))
        {
            return Ok(crate::collection::Collection::from_entries(
                documents
                    .into_iter()
                    .map(|doc| (doc.id.clone().expect("checked document ID"), doc)),
            ));
        }
        Ok(documents.into_iter().collect())
    }

    /// A positive limit reads the first documents. A negative limit reads the last.
    pub async fn take(&self, limit: i64) -> Result<Vec<Document>, Error> {
        let count = usize::try_from(limit.unsigned_abs()).unwrap_or(usize::MAX);
        if count == 0 {
            return Ok(Vec::new());
        }

        let descending = limit < 0;
        let mut documents = Vec::new();
        let mut scan = self.scan_in_order(count.min(self.page_size.get()), descending).await?;
        while documents.len() < count {
            let Some(hit) = scan.next_hit().await? else {
                break;
            };
            documents.push(hit.document);
        }
        scan.close().await?;
        if descending {
            documents.reverse();
        }
        Ok(documents)
    }

    async fn scan_in_order(&self, size: usize, descending: bool) -> Result<super::Scan, Error> {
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
        self.client.start_scan(&self.index, &body, "1m").await
    }
}
