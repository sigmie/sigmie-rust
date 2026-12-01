use std::{collections::HashMap, sync::Arc};

use crate::analytics::Dashboard;
use crate::engine::{
    BulkResponse, Client, Collection, Document, Error, IndexDefinition, ManagedIndex, Refresh,
    SearchResponse,
};
use crate::search::{
    MultiSearch, PreparedSemanticSearch, Properties, Search, analysis::Analysis, parse_filter,
};
use crate::semantic::{
    EmbeddingProvider, FieldKind, RerankProvider, SemanticField, SemanticQuery, SemanticSearch,
};
use serde_json::{Map, Value, json};

#[derive(Clone)]
pub enum Provider {
    Embeddings(Arc<dyn EmbeddingProvider>),
    Rerank(Arc<dyn RerankProvider>),
}

/// Shared application configuration for constructing named indexes.
#[derive(Clone)]
pub struct Sigmie {
    client: Client,
    application: String,
    providers: HashMap<String, Provider>,
}

impl Sigmie {
    pub fn new(client: Client) -> Self {
        Self { client, application: String::new(), providers: HashMap::new() }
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

    pub fn register_api(&mut self, name: impl Into<String>, provider: Provider) -> &mut Self {
        self.providers.insert(name.into(), provider);
        self
    }

    pub fn api(&self, name: &str) -> Result<&Provider, Error> {
        self.providers.get(name).ok_or_else(|| {
            Error::Validation(format!("API '{name}' is not registered."))
        })
    }

    pub fn has_api(&self, name: &str) -> bool {
        self.providers.contains_key(name)
    }

    pub fn reranker(&self, name: &str) -> Result<&dyn RerankProvider, Error> {
        match self.api(name)? {
            Provider::Rerank(provider) => Ok(provider.as_ref()),
            Provider::Embeddings(_) => Err(Error::Validation(
                format!("Registered API \"{name}\" is not a reranking provider."))),
        }
    }

    pub fn index(
        &self, name: impl Into<String>, properties: Properties,
    ) -> Result<SigmieIndex, Error> {
        let mut index = SigmieIndex::new(self.client.clone(), name, properties)?;
        for (name, provider) in &self.providers {
            if let Provider::Embeddings(provider) = provider {
                index = index.with_embedding_provider(name.clone(), provider.clone());
            }
        }
        Ok(index)
    }
}

/// A named index that uses the same property blueprint for creation, writes and queries.
#[derive(Clone)]
pub struct SigmieIndex {
    client: Client,
    name: String,
    properties: Properties,
    metadata: Map<String, Value>,
    write_collection: Collection,
    semantic_fields: Option<Vec<SemanticField>>,
    embedding_providers: HashMap<String, Arc<dyn EmbeddingProvider>>,
    pub analysis: Analysis,
    pub shards: u32,
    pub replicas: u32,
}

impl SigmieIndex {
    pub fn new(
        client: Client,
        name: impl Into<String>,
        properties: Properties,
    ) -> Result<Self, Error> {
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
            embedding_providers: HashMap::new(),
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

    pub fn with_embedding_provider(
        mut self,
        name: impl Into<String>,
        provider: Arc<dyn EmbeddingProvider>,
    ) -> Self {
        self.embedding_providers.insert(name.into(), provider);
        self
    }

    pub fn collect(&self) -> Collection {
        let mut collection = self.write_collection.clone();
        if let Some(fields) = &self.semantic_fields {
            collection = collection.with_semantic_fields(fields.clone());
        }
        for (name, provider) in &self.embedding_providers {
            collection = collection.with_embedding_provider(name, provider.clone());
        }
        collection
    }

    pub async fn merge(
        &self,
        documents: &[Document],
        refresh: Refresh,
    ) -> Result<BulkResponse, Error> {
        self.collect().with_refresh(refresh).merge(documents).await
    }

    pub fn search(&self) -> Search<'_> {
        let mut search = Search::new(&self.properties);
        search.engine = self.client.engine();
        search
    }

    pub async fn find(&self, configure: impl FnOnce(&mut Search<'_>)) -> Result<Value, Error> {
        let mut search = self.search();
        configure(&mut search);
        search.execute(&self.client, &self.name).await
    }

    pub async fn prepare_semantic_search(
        &self,
        inputs: &[SemanticQuery],
        configure: impl FnOnce(&mut Search<'_>, &mut SemanticSearch),
    ) -> Result<PreparedSemanticSearch<'_>, Error> {
        let mut search = self.search();
        let mut semantic = SemanticSearch {
            engine: self.client.engine(),
            ..Default::default()
        };
        configure(&mut search, &mut semantic);
        semantic.engine = self.client.engine();
        let providers = self
            .embedding_providers
            .iter()
            .map(|(name, provider)| (name.clone(), provider.as_ref()))
            .collect();
        semantic
            .prepare_search(
                &search,
                self.semantic_fields.as_deref().unwrap_or_default(),
                inputs,
                &providers,
                &mut HashMap::new(),
            )
            .await
            .map_err(|error| Error::Embedding(Box::new(error)))
    }

    pub async fn find_semantic(
        &self,
        inputs: &[SemanticQuery],
        configure: impl FnOnce(&mut Search<'_>, &mut SemanticSearch),
    ) -> Result<Value, Error> {
        self.prepare_semantic_search(inputs, configure)
            .await?
            .execute(&self.client, &self.name)
            .await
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

    pub fn add_search<'a>(
        &'a self,
        batch: &mut MultiSearch<'a>,
        name: &str,
        configure: impl FnOnce(&mut Search<'a>),
    ) {
        let mut search = self.search();
        configure(&mut search);
        batch.add(self.name(), name, search);
    }

    pub fn add_filter(
        &self,
        batch: &mut MultiSearch<'_>,
        name: &str,
        expression: &str,
    ) -> Result<(), Error> {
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
        body["mappings"]["_meta"].as_object_mut().expect("index metadata is an object")
            .extend(self.metadata.clone());
        if let Some(fields) = self
            .semantic_fields
            .as_deref()
            .filter(|fields| !fields.is_empty())
        {
            crate::semantic::author_mapping(
                &mut body["mappings"],
                &self.properties,
                fields,
                engine,
            )
            .map_err(|error| Error::Embedding(Box::new(error)))?;
            if engine == crate::engine::Engine::OpenSearch
                && fields.iter().any(|field| !field.vectors.is_empty())
            {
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
        self.client
            .create_managed_index(&self.name, &self.definition()?)
            .await
    }

    pub async fn update(&self) -> Result<ManagedIndex, Error> {
        self.client
            .upsert_index(&self.name, &self.definition()?)
            .await
    }

    pub async fn refresh(&self) -> Result<(), Error> {
        self.collect().refresh().await
    }

    pub async fn delete(&self) -> Result<(), Error> {
        let Some(raw) = self.client.get_index(&self.name).await? else {
            return Ok(());
        };
        let targets = raw
            .as_object()
            .ok_or(Error::InvalidResponse("expected index metadata"))?;
        for (physical, metadata) in targets {
            crate::engine::literal_name(physical)?;
            if physical != &self.name && !metadata["aliases"][&self.name].is_object() {
                return Err(Error::InvalidResponse(
                    "index does not match the requested name or alias",
                ));
            }
        }
        for physical in targets.keys() {
            self.client.delete_index(physical).await?;
        }
        Ok(())
    }
}
