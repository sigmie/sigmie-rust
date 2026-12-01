use crate::analytics::Dashboard;
use crate::engine::{BulkResponse, Client, Collection, Document, Error, IndexDefinition, ManagedIndex, Refresh, SearchResponse};
use crate::search::{MultiSearch, Properties, Search, analysis::Analysis, parse_filter};
use serde_json::{Value, json};

/// A named index that uses the same property blueprint for creation, writes and queries.
#[derive(Clone)]
pub struct SigmieIndex {
    client: Client,
    name: String,
    properties: Properties,
    write_collection: Collection,
    pub analysis: Analysis,
    pub shards: u32,
    pub replicas: u32,
}

impl SigmieIndex {
    pub fn new(client: Client, name: impl Into<String>, properties: Properties) -> Result<Self, Error> {
        let name = name.into();
        crate::engine::literal_name(&name)?;
        let write_collection = client.collection(&name).with_properties(properties.clone());
        let mut analysis = Analysis::default();
        analysis.analyzer("default", "standard", &[], &["lowercase"]);
        Ok(Self { client, name, properties, write_collection, analysis, shards: 1, replicas: 2 })
    }

    pub fn name(&self) -> &str { &self.name }
    pub fn properties(&self) -> &Properties { &self.properties }
    pub fn client(&self) -> &Client { &self.client }

    /// Configure the write target, embedding providers or collection hooks independently of reads.
    pub fn with_write_collection(mut self, collection: Collection) -> Self {
        self.write_collection = collection.with_properties(self.properties.clone());
        self
    }

    pub fn collect(&self) -> Collection { self.write_collection.clone() }

    pub async fn merge(&self, documents: &[Document], refresh: Refresh) -> Result<BulkResponse, Error> {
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

    pub async fn query(&self, body: &Value) -> Result<SearchResponse, Error> {
        self.client.search(&self.name, body).await
    }

    fn filter_body(&self, expression: &str) -> Result<Value, Error> {
        let query = parse_filter(&self.properties, expression)
            .and_then(|parsed| parsed.strict()).map_err(Error::Validation)?;
        Ok(json!({"query":query}))
    }

    pub async fn filter(&self, expression: &str) -> Result<SearchResponse, Error> {
        self.query(&self.filter_body(expression)?).await
    }

    pub fn add_search<'a>(&'a self, batch: &mut MultiSearch<'a>, name: &str, configure: impl FnOnce(&mut Search<'a>)) {
        let mut search = self.search();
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
                if field.ty() == "nested" { paths.push(path.clone()); }
                if !field.children.0.is_empty() {
                    nested_paths(&field.children, &format!("{path}."), paths);
                }
            }
        }
        nested_paths(&self.properties, "", &mut dashboard.scopes.nested);
        dashboard
    }

    pub fn definition(&self) -> Result<IndexDefinition, Error> {
        let body = self.analysis.try_index_body_for(&self.properties, self.shards, self.replicas, self.client.engine())
            .map_err(Error::Validation)?;
        IndexDefinition::new(&body["settings"], &body["mappings"])
    }

    pub async fn exists(&self) -> Result<bool, Error> { self.client.index_exists(&self.name).await }

    pub async fn create(&self) -> Result<ManagedIndex, Error> {
        self.client.create_managed_index(&self.name, &self.definition()?).await
    }

    pub async fn update(&self) -> Result<ManagedIndex, Error> {
        self.client.upsert_index(&self.name, &self.definition()?).await
    }

    pub async fn refresh(&self) -> Result<(), Error> { self.collect().refresh().await }

    pub async fn delete(&self) -> Result<(), Error> {
        let Some(raw) = self.client.get_index(&self.name).await? else { return Ok(()) };
        let targets = raw.as_object().ok_or(Error::InvalidResponse("expected index metadata"))?;
        for (physical, metadata) in targets {
            crate::engine::literal_name(physical)?;
            if physical != &self.name && !metadata["aliases"][&self.name].is_object() {
                return Err(Error::InvalidResponse("index does not match the requested name or alias"));
            }
        }
        for physical in targets.keys() {
            self.client.delete_index(physical).await?;
        }
        Ok(())
    }
}
