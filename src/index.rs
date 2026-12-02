use std::{collections::HashMap, fmt, mem::discriminant, ops::Index, sync::Arc};

use crate::analytics::Dashboard;
use crate::engine::{
    BulkResponse, Client, Collection, CollectionHook, Document, Error, IndexDefinition, IndexRebuild, ManagedIndex,
    Refresh, SearchResponse,
};
use crate::search::{
    MultiSearch, PaginationError, Parsed, PreparedSemanticSearch, Properties, Search, SearchResult, SearchTemplate,
    analysis::Analysis, parse_filter,
};
use crate::semantic::{EmbeddingProvider, FieldKind, RerankProvider, SemanticField, SemanticQuery, SemanticSearch};
use serde_json::{Map, Value, json};

/// An embedding or reranking provider registered with the facade.
#[derive(Clone)]
pub enum Provider {
    Embeddings(Arc<dyn EmbeddingProvider>),
    Rerank(Arc<dyn RerankProvider>),
}

impl fmt::Debug for Provider {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Embeddings(_) => formatter.debug_tuple("Embeddings").finish_non_exhaustive(),
            Self::Rerank(_) => formatter.debug_tuple("Rerank").finish_non_exhaustive(),
        }
    }
}

impl Provider {
    fn as_embeddings(&self) -> Option<&dyn EmbeddingProvider> {
        match self {
            Self::Embeddings(provider) => Some(provider.as_ref()),
            Self::Rerank(_) => None,
        }
    }
}

/// Named providers available to a facade, index, or collection hook.
/// A name can hold one registration per capability. A new registration replaces
/// the same capability, and untyped lookup returns the latest registration.
#[derive(Clone, Default)]
pub struct ProviderRegistry(HashMap<String, Vec<Provider>>);

impl ProviderRegistry {
    pub fn get(&self, name: &str) -> Option<&Provider> {
        self.0.get(name)?.last()
    }

    pub fn embedding(&self, name: &str) -> Option<&dyn EmbeddingProvider> {
        self.0.get(name)?.iter().find_map(Provider::as_embeddings)
    }

    pub fn reranker(&self, name: &str) -> Option<&dyn RerankProvider> {
        self.0.get(name)?.iter().find_map(|provider| match provider {
            Provider::Rerank(provider) => Some(provider.as_ref()),
            Provider::Embeddings(_) => None,
        })
    }

    pub(crate) fn embeddings(&self) -> impl Iterator<Item = (String, &dyn EmbeddingProvider)> {
        self.0.iter().filter_map(|(name, providers)| {
            providers
                .iter()
                .find_map(Provider::as_embeddings)
                .map(|provider| (name.clone(), provider))
        })
    }

    pub(crate) fn insert(&mut self, name: String, provider: Provider) {
        let providers = self.0.entry(name).or_default();
        let capability = discriminant(&provider);
        providers.retain(|entry| discriminant(entry) != capability);
        providers.push(provider);
    }

    pub(crate) fn overlay(&mut self, other: &Self) {
        for (name, providers) in &other.0 {
            for provider in providers {
                self.insert(name.clone(), provider.clone());
            }
        }
    }
}

impl Index<&str> for ProviderRegistry {
    type Output = Provider;

    fn index(&self, name: &str) -> &Self::Output {
        self.get(name).expect("no provider registered with this name")
    }
}

/// Shared application configuration for constructing named indexes.
#[derive(Clone)]
pub struct Sigmie {
    client: Client,
    application: String,
    providers: ProviderRegistry,
}

impl fmt::Debug for Sigmie {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Sigmie")
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

static PLUGINS: std::sync::RwLock<Vec<String>> = std::sync::RwLock::new(Vec::new());

impl Sigmie {
    /// Run a package's registration immediately against this facade.
    pub fn extend(&mut self, register: impl FnOnce(&mut Self)) {
        register(self);
    }

    /// Add a hook to collections and rebuilds created by this facade.
    pub fn add_collection_hook(&mut self, hook: Arc<dyn CollectionHook>) {
        self.client = self.client.clone().with_collection_hook(hook);
    }

    /// Register plugin names for this process. Registration accumulates across clients.
    pub fn register_plugins(names: impl IntoIterator<Item = impl Into<String>>) {
        let names: Vec<_> = names.into_iter().map(Into::into).collect();
        PLUGINS.write().expect("plugin registry lock poisoned").extend(names);
    }

    /// Return names in registration order, including repeated registrations.
    pub fn registered_plugins() -> Vec<String> {
        PLUGINS.read().expect("plugin registry lock poisoned").clone()
    }

    /// Check the exact, case-sensitive name supplied during registration.
    pub fn is_plugin_registered(name: &str) -> bool {
        PLUGINS
            .read()
            .expect("plugin registry lock poisoned")
            .iter()
            .any(|entry| entry == name)
    }

    /// Create an application facade around a shared search client.
    #[must_use]
    pub fn new(client: Client) -> Self {
        Self {
            client,
            application: String::new(),
            providers: ProviderRegistry::default(),
        }
    }

    pub fn application(&mut self, application: impl Into<String>) -> &mut Self {
        self.application = application.into();
        self
    }

    pub fn application_name(&self) -> &str {
        &self.application
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn is_serverless(&self) -> bool {
        self.client.is_serverless()
    }

    pub async fn is_connected(&self) -> bool {
        self.client.is_connected().await
    }

    /// Register a provider by name and replace any registration of the same capability.
    pub fn register_api(&mut self, name: impl Into<String>, provider: Provider) -> &mut Self {
        self.providers.insert(name.into(), provider);
        self
    }

    /// Return the latest provider registered under this name.
    pub fn api(&self, name: &str) -> Result<&Provider, Error> {
        self.providers
            .get(name)
            .ok_or_else(|| Error::Validation(format!("API '{name}' is not registered.")))
    }

    pub fn has_api(&self, name: &str) -> bool {
        self.providers.get(name).is_some()
    }

    pub fn reranker(&self, name: &str) -> Result<&dyn RerankProvider, Error> {
        if let Some(provider) = self.providers.reranker(name) {
            return Ok(provider);
        }
        self.api(name)?;
        Err(Error::Validation(format!(
            "Registered API \"{name}\" is not a reranking provider."
        )))
    }

    /// Bind an index name and schema to this facade's client and providers.
    pub fn index(&self, name: impl Into<String>, properties: Properties) -> Result<SigmieIndex, Error> {
        let mut index = SigmieIndex::new(self.client.clone(), name, properties)?;
        index.providers.clone_from(&self.providers);
        Ok(index)
    }

    /// Resume the pending rebuild of an alias with the APIs registered on this facade.
    pub async fn rebuilding(&self, alias: &str) -> Result<Option<IndexRebuild>, Error> {
        Ok(self
            .client
            .rebuilding(alias)
            .await?
            .map(|rebuild| rebuild.with_providers(&self.providers)))
    }
}

/// A named index that uses the same property blueprint for creation, writes and queries.
#[derive(Clone)]
#[must_use]
pub struct SigmieIndex {
    client: Client,
    name: String,
    properties: Properties,
    metadata: Map<String, Value>,
    write_collection: Collection,
    semantic_fields: Option<Vec<SemanticField>>,
    providers: ProviderRegistry,
    pub analysis: Analysis,
    pub shards: u32,
    pub replicas: u32,
}

impl fmt::Debug for SigmieIndex {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SigmieIndex")
            .field("name", &self.name)
            .field("client", &self.client)
            .finish_non_exhaustive()
    }
}

/// An index-bound search for text, semantic inputs or both.
#[must_use = "a search runs when you call get"]
pub struct IndexSearch<'a> {
    index: &'a SigmieIndex,
    search: Search<'a>,
    semantic: Option<(&'a [SemanticQuery], SemanticSearch)>,
}

impl fmt::Debug for IndexSearch<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("IndexSearch")
            .field("index", &self.index.name)
            .field("size", &self.search.size)
            .finish_non_exhaustive()
    }
}

impl<'a> IndexSearch<'a> {
    /// Set the schema-aware filter expression.
    pub fn filter(mut self, expression: impl Into<String>) -> Self {
        self.search.filters = expression.into();
        self
    }

    /// Set the schema-aware sort expression.
    pub fn sort(mut self, expression: impl Into<String>) -> Self {
        self.search.sort = expression.into();
        self
    }

    /// Set the facet expression for counts or statistics over matching documents.
    pub fn facets(mut self, expression: impl Into<String>) -> Self {
        self.search.facets = expression.into();
        self
    }

    /// Set the maximum number of hits to return.
    pub fn size(mut self, size: usize) -> Self {
        self.search.size = size;
        self
    }

    /// Start at a zero-based offset and clear any cursor.
    pub fn offset(mut self, offset: usize) -> Self {
        self.search.offset(offset);
        self
    }

    /// Select a one-based page and clear any cursor.
    ///
    /// # Errors
    ///
    /// Returns [`PaginationError`] if the page is zero or its offset overflows.
    pub fn page(mut self, page: usize, per_page: usize) -> Result<Self, PaginationError> {
        self.search.page(page, per_page)?;
        Ok(self)
    }

    /// Continue after the previous hit's sort values and reset the offset.
    pub fn after(mut self, sort: Vec<Value>) -> Self {
        self.search.after(sort);
        self
    }

    /// Highlight matching text with the supplied tags. An empty field list clears highlighting.
    pub fn highlight(mut self, fields: &[&str], pre_tag: &str, post_tag: &str) -> Self {
        self.search.highlighting(fields, pre_tag, post_tag);
        self
    }

    /// Collapse hits by field and include up to `top` additional hits per group.
    pub fn collapse(mut self, field: &str, top: usize) -> Self {
        self.search.unique_by(field, top);
        self
    }

    /// Apply a builder step only when `condition` is true.
    pub fn when(self, condition: bool, configure: impl FnOnce(Self) -> Self) -> Self {
        if condition { configure(self) } else { self }
    }

    /// Apply a builder step with the supplied option, such as a filter from request parameters.
    pub fn when_some<T>(self, value: Option<T>, configure: impl FnOnce(Self, T) -> Self) -> Self {
        match value {
            Some(value) => configure(self, value),
            None => self,
        }
    }

    /// Configure keyword search options beyond the common builder methods.
    pub fn configure(mut self, configure: impl FnOnce(&mut Search<'a>)) -> Self {
        configure(&mut self.search);
        self
    }

    /// Combine the text query with semantic inputs. Use empty text for semantic-only search.
    pub fn semantic(self, inputs: &'a [SemanticQuery]) -> Self {
        self.semantic_with(inputs, |_| {})
    }

    pub fn semantic_with(mut self, inputs: &'a [SemanticQuery], configure: impl FnOnce(&mut SemanticSearch)) -> Self {
        let mut settings = SemanticSearch {
            engine: self.index.client.engine(),
            ..Default::default()
        };
        configure(&mut settings);
        self.semantic = Some((inputs, settings));
        self
    }

    /// Build the hit request and its diagnostics without querying the search engine.
    /// Semantic inputs may call an embedding provider.
    pub async fn request(&self) -> Result<Parsed, Error> {
        if let Some((inputs, settings)) = &self.semantic {
            let prepared = self
                .index
                .prepare_semantic(&self.search, inputs, settings.clone())
                .await?;
            return Ok(prepared.into_request());
        }
        self.search
            .bound_to(self.index.client.engine())
            .build(false)
            .map_err(Error::from)
    }

    /// Execute the search and return formatted hits, facets, and diagnostics.
    pub async fn get(&self) -> Result<SearchResult, Error> {
        let client = &self.index.client;
        let name = &self.index.name;
        let output = if let Some((inputs, settings)) = &self.semantic {
            self.index
                .prepare_semantic(&self.search, inputs, settings.clone())
                .await?
                .run(client, name)
                .await?
        } else {
            self.search.run(client, name).await?
        };
        output.typed()
    }
}

impl SigmieIndex {
    /// Bind an index name and schema directly to an engine client.
    pub fn new(client: Client, name: impl Into<String>, properties: Properties) -> Result<Self, Error> {
        let name = name.into();
        crate::engine::literal_name(&name)?;
        let write_collection = client.collection(&name).with_properties(properties.clone());
        let mut analysis = Analysis::default();
        analysis.analyzer("default", "standard", &[], &["lowercase"]);
        Ok(Self {
            client,
            name,
            properties,
            metadata: Map::new(),
            write_collection,
            analysis,
            semantic_fields: None,
            providers: ProviderRegistry::default(),
            shards: 1,
            replicas: 2,
        })
    }

    /// Merge custom keys into the mapping metadata. The latest value wins for each key.
    pub fn with_metadata(mut self, metadata: Map<String, Value>) -> Self {
        self.metadata.extend(metadata);
        self
    }

    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn properties(&self) -> &Properties {
        &self.properties
    }
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// Configure the write target, embedding providers or collection hooks independently of reads.
    pub fn with_write_collection(mut self, collection: Collection) -> Self {
        self.write_collection = collection.with_properties(self.properties.clone());
        self
    }

    pub fn with_semantic_fields(mut self, fields: impl IntoIterator<Item = SemanticField>) -> Self {
        self.semantic_fields = Some(
            fields
                .into_iter()
                .map(|mut field| {
                    if field.kind == FieldKind::Text
                        && let Some((mapped, _)) = self.properties.resolve(&field.path)
                    {
                        field.kind = mapped.semantic_kind();
                    }
                    field
                })
                .collect(),
        );
        self
    }

    /// Set an index embedding provider, overriding an inherited embedding with the same name.
    pub fn with_embedding_provider(mut self, name: impl Into<String>, provider: Arc<dyn EmbeddingProvider>) -> Self {
        self.providers.insert(name.into(), Provider::Embeddings(provider));
        self
    }

    /// Build the write collection. Index providers override its registrations of the same capability and name.
    pub fn collect(&self) -> Collection {
        let mut collection = self.write_collection.clone();
        if let Some(fields) = &self.semantic_fields {
            collection = collection.with_semantic_fields(fields.clone());
        }
        collection.with_providers(&self.providers)
    }

    pub async fn merge(&self, documents: &[Document], refresh: Refresh) -> Result<BulkResponse, Error> {
        self.collect().with_refresh(refresh).merge(documents).await
    }

    /// Start a search for this index. Pass empty text to omit the keyword query.
    pub fn search(&self, text: &str) -> IndexSearch<'_> {
        let mut search = self.search_request();
        if !text.is_empty() {
            search.query(text);
        }
        IndexSearch {
            index: self,
            search,
            semantic: None,
        }
    }

    /// Start a low-level search request with this index's schema and engine.
    pub fn search_request(&self) -> Search<'_> {
        let mut search = Search::new(&self.properties);
        search.engine = self.client.engine();
        search
    }

    /// Build a stored search template with this index's schema, engine, and vector definitions.
    pub fn search_template(&self) -> SearchTemplate<'_> {
        SearchTemplate {
            semantic_fields: self.semantic_fields.clone().unwrap_or_default(),
            ..SearchTemplate::new(self.search_request())
        }
    }

    /// Prepare a semantic request for batch execution or cursor iteration.
    pub async fn prepare_semantic_search(
        &self,
        inputs: &[SemanticQuery],
        configure: impl FnOnce(&mut Search<'_>, &mut SemanticSearch),
    ) -> Result<PreparedSemanticSearch<'_>, Error> {
        let mut search = self.search_request();
        let mut semantic = SemanticSearch {
            engine: self.client.engine(),
            ..Default::default()
        };
        configure(&mut search, &mut semantic);
        self.prepare_semantic(&search, inputs, semantic).await
    }

    async fn prepare_semantic<'a>(
        &self,
        search: &Search<'a>,
        inputs: &[SemanticQuery],
        mut semantic: SemanticSearch,
    ) -> Result<PreparedSemanticSearch<'a>, Error> {
        semantic.engine = self.client.engine();
        let providers = self.providers.embeddings().collect();
        semantic
            .prepare_search(
                search,
                self.semantic_fields.as_deref().unwrap_or_default(),
                inputs,
                &providers,
                &mut HashMap::new(),
            )
            .await
            .map_err(|error| Error::Embedding(Box::new(error)))
    }

    pub async fn query(&self, body: &Value) -> Result<SearchResponse, Error> {
        self.client.search(&self.name, body).await
    }

    fn filter_body(&self, expression: &str) -> Result<Value, Error> {
        let query = parse_filter(&self.properties, expression)
            .and_then(|parsed| parsed.strict())
            .map_err(Error::Validation)?;
        Ok(json!({"query":query}))
    }

    pub async fn filter(&self, expression: &str) -> Result<SearchResponse, Error> {
        self.query(&self.filter_body(expression)?).await
    }

    pub fn add_search<'a>(&'a self, batch: &mut MultiSearch<'a>, name: &str, configure: impl FnOnce(&mut Search<'a>)) {
        let mut search = self.search_request();
        configure(&mut search);
        batch.add(self.name(), name, search);
    }

    pub fn add_filter(&self, batch: &mut MultiSearch<'_>, name: &str, expression: &str) -> Result<(), Error> {
        batch.raw(self.name(), name, self.filter_body(expression)?);
        Ok(())
    }

    pub fn analytics(&self) -> Dashboard<'_> {
        let mut dashboard = Dashboard::default();
        dashboard.properties = self.properties.clone();
        fn nested_paths(props: &Properties, prefix: &str, paths: &mut Vec<String>) {
            for field in &props.0 {
                let path = format!("{prefix}{}", field.name);
                if field.ty() == "nested" {
                    paths.push(path.clone());
                }
                if !field.children.0.is_empty() {
                    nested_paths(&field.children, &format!("{path}."), paths);
                }
            }
        }
        nested_paths(&self.properties, "", &mut dashboard.scopes.nested);
        dashboard
    }

    pub fn definition(&self) -> Result<IndexDefinition, Error> {
        let engine = self.client.engine();
        let mut body = self
            .analysis
            .try_index_body_for(&self.properties, self.shards, self.replicas, engine)
            .map_err(Error::Validation)?;
        body["mappings"]["_meta"]
            .as_object_mut()
            .expect("index metadata is an object")
            .extend(self.metadata.clone());
        if let Some(fields) = self.semantic_fields.as_deref().filter(|fields| !fields.is_empty()) {
            crate::semantic::author_mapping(&mut body["mappings"], &self.properties, fields, engine)
                .map_err(|error| Error::Embedding(Box::new(error)))?;
            if engine == crate::engine::Engine::OpenSearch && fields.iter().any(|field| !field.vectors.is_empty()) {
                body["settings"]["knn"] = json!(true);
            }
        }
        if self.client.is_serverless() {
            let settings = body["settings"].as_object_mut().expect("index settings are an object");
            settings.remove("number_of_shards");
            settings.remove("number_of_replicas");
        }
        IndexDefinition::new(&body["settings"], &body["mappings"])
    }

    pub async fn exists(&self) -> Result<bool, Error> {
        self.client.index_exists(&self.name).await
    }

    pub async fn create(&self) -> Result<ManagedIndex, Error> {
        self.client.create_managed_index(&self.name, &self.definition()?).await
    }

    /// Start a rebuild whose collection uses this index's write configuration.
    pub async fn start_rebuild(&self) -> Result<IndexRebuild, Error> {
        Ok(self
            .client
            .start_rebuild(&self.name, &self.definition()?)
            .await?
            .with_collection(self.collect()))
    }

    /// Resume this index's pending rebuild with its current write configuration.
    pub async fn rebuilding(&self) -> Result<Option<IndexRebuild>, Error> {
        Ok(self
            .client
            .rebuilding(&self.name)
            .await?
            .map(|rebuild| rebuild.with_collection(self.collect())))
    }

    pub async fn update(&self) -> Result<ManagedIndex, Error> {
        self.client.upsert_index(&self.name, &self.definition()?).await
    }

    pub async fn refresh(&self) -> Result<(), Error> {
        self.collect().refresh().await
    }

    pub async fn delete(&self) -> Result<(), Error> {
        self.client.delete_indices(&[&self.name]).await
    }
}
