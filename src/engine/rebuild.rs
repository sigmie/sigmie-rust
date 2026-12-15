use std::future::Future;

use reqwest::Method;
use serde_json::{Value, json};

use crate::ProviderRegistry;

use super::{
    Client, Collection, Error, IndexDefinition, ManagedIndex,
    definition::{CONTENT_BLOCKS, METADATA_BLOCKS, unsigned},
    generation::{generation_prefix, literal_name, marker, next_generation},
    lifecycle::{
        Promotion, PromotionGuard, RestoreSettings, add_alias, decode_indices, lifecycle_error, pending_marker,
        recovery_error, remove_alias,
    },
    transport::{Body, target},
};

/// A generation that can be filled from the original documents and promoted later.
#[derive(Clone)]
pub struct IndexRebuild {
    client: Client,
    promotion: Promotion,
    collection: Collection,
}

impl Client {
    pub async fn start_rebuild(&self, alias: &str, definition: &IndexDefinition) -> Result<IndexRebuild, Error> {
        literal_name(alias)?;
        let sources = self.alias_sources(alias).await?;
        if sources.is_empty() && self.index_exists(alias).await? {
            return Err(lifecycle_error(format!("'{alias}' is already in use")));
        }
        let routing = sources
            .values()
            .next()
            .and_then(|options| options["index_routing"].as_str())
            .map(str::to_owned);
        let mut pending_options = json!({"is_hidden": true});
        if let Some(routing) = &routing {
            pending_options["index_routing"] = json!(routing);
        }
        let (settings, build_settings) = RestoreSettings::prepare(definition, self.is_serverless(), true);
        let sources = sources.into_keys().collect::<Vec<_>>();
        let mut mappings = definition.mappings().clone();
        let meta = mappings
            .as_object_mut()
            .expect("definition mappings are an object")
            .entry("_meta")
            .or_insert_with(|| json!({}));
        let meta = meta
            .as_object_mut()
            .ok_or(Error::InvalidInput("expected an index mapping _meta object"))?;
        meta.extend([
            ("rebuild_of".into(), json!(alias)),
            ("rebuild_replicas".into(), json!(settings.replicas)),
            ("rebuild_refresh".into(), json!(settings.refresh)),
            ("rebuild_targets".into(), json!(sources)),
            ("rebuild_deferred_blocks".into(), json!(settings.blocks)),
        ]);

        for stale in self.pending_rebuilds(alias).await? {
            stale.abort().await?;
        }
        let name = next_generation(alias);
        self.put_index(
            &name,
            &json!({
                "settings": build_settings,
                "mappings": mappings,
                "aliases": {pending_marker(&name): pending_options},
            }),
        )
        .await?;

        Ok(IndexRebuild::new(
            self,
            Promotion {
                sources,
                destination: name,
                old_alias: alias.into(),
                new_alias: alias.into(),
                settings,
                guard: PromotionGuard::Rebuild { fill_routing: routing },
            },
        ))
    }

    /// Find the newest pending generation, including hidden generations created by PHP.
    pub async fn rebuilding(&self, alias: &str) -> Result<Option<IndexRebuild>, Error> {
        literal_name(alias)?;
        Ok(self.pending_rebuilds(alias).await?.into_iter().next())
    }

    async fn pending_rebuilds(&self, alias: &str) -> Result<Vec<IndexRebuild>, Error> {
        let pattern = format!("{}_*", generation_prefix(alias));
        let path = target(&pattern, "")?;
        let response = self
            .send(
                Method::GET,
                &path,
                &[("expand_wildcards", "open,hidden"), ("allow_no_indices", "true")],
                Body::Empty,
            )
            .await?;
        let mut pending = Vec::new();
        for (name, raw) in decode_indices(response.json)? {
            let meta = &raw["mappings"]["_meta"];
            let options = &raw["aliases"][pending_marker(&name)];
            if !options.is_object() || meta["rebuild_of"] != alias {
                continue;
            }

            let sources = match meta.get("rebuild_targets") {
                Some(targets) => names(targets)?,
                None => Vec::new(),
            };
            let settings = RestoreSettings {
                replicas: match meta.get("rebuild_replicas") {
                    Some(Value::Null) => None,
                    Some(value) => {
                        Some(unsigned(value).ok_or(Error::InvalidResponse("invalid rebuild replica count"))?)
                    }
                    None => Some(0),
                },
                refresh: meta["rebuild_refresh"]
                    .as_str()
                    .unwrap_or(if self.is_serverless() { "5s" } else { "1s" })
                    .into(),
                blocks: deferred_blocks(meta.get("rebuild_deferred_blocks"))?,
                final_pipeline: None,
            };
            let date = unsigned(&raw["settings"]["index"]["creation_date"]).unwrap_or(0);
            pending.push((
                date,
                IndexRebuild::new(
                    self,
                    Promotion {
                        sources,
                        destination: name,
                        old_alias: alias.into(),
                        new_alias: alias.into(),
                        settings,
                        guard: PromotionGuard::Rebuild {
                            fill_routing: options["index_routing"].as_str().map(str::to_owned),
                        },
                    },
                ),
            ));
        }
        pending.sort_unstable_by(|(left_date, left), (right_date, right)| {
            (right_date, right.name()).cmp(&(left_date, left.name()))
        });
        Ok(pending.into_iter().map(|(_, rebuild)| rebuild).collect())
    }

    pub async fn rebuild_index<F, T>(
        &self,
        alias: &str,
        definition: &IndexDefinition,
        min_documents: u64,
        fill: impl FnOnce(Collection) -> F,
    ) -> Result<ManagedIndex, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        let rebuild = self.start_rebuild(alias, definition).await?;
        if let Err(cause) = fill(rebuild.collection()).await {
            return match rebuild.abort().await {
                Ok(()) => Err(cause),
                Err(recovery) => Err(recovery_error(cause, recovery)),
            };
        }
        rebuild.finish(min_documents).await
    }
}

impl IndexRebuild {
    fn new(client: &Client, promotion: Promotion) -> Self {
        let routing = match &promotion.guard {
            PromotionGuard::Rebuild { fill_routing } => fill_routing.clone(),
            _ => None,
        };
        let collection = client.collection(&promotion.new_alias).for_rebuild(
            client,
            promotion.pending_marker(),
            &promotion.new_alias,
            routing,
        );
        Self {
            client: client.clone(),
            promotion,
            collection,
        }
    }

    pub(crate) fn with_collection(mut self, collection: Collection) -> Self {
        let routing = match &self.promotion.guard {
            PromotionGuard::Rebuild { fill_routing } => fill_routing.clone(),
            _ => None,
        };
        self.collection = collection.for_rebuild(&self.client, self.promotion.pending_marker(), self.alias(), routing);
        self
    }

    pub(crate) fn with_providers(mut self, providers: &ProviderRegistry) -> Self {
        self.collection = self.collection.with_providers(providers);
        self
    }

    pub fn alias(&self) -> &str {
        &self.promotion.new_alias
    }

    pub fn name(&self) -> &str {
        &self.promotion.destination
    }

    pub fn collection(&self) -> Collection {
        self.collection.clone()
    }

    pub async fn count(&self) -> Result<u64, Error> {
        self.client.refresh(self.name()).await?;
        self.client.count(self.name(), None).await
    }

    pub async fn finish(&self, min_documents: u64) -> Result<ManagedIndex, Error> {
        if !self.promotion.is_live(&self.client).await? {
            self.promotion.swap_actions(&self.client).await?;
            if self
                .promotion
                .settings
                .blocks
                .iter()
                .any(|block| block == "blocks.read")
            {
                // A failed alias change can leave this block set from the previous finish.
                self.client
                    .put_index_settings(self.name(), &json!({"blocks.read": false}))
                    .await?;
            }
            let count = self.count().await?;
            if count < min_documents {
                self.abort().await?;
                return Err(lifecycle_error(format!(
                    "rebuild of '{}' has {count} documents, requires {min_documents}",
                    self.alias()
                )));
            }

            self.promotion
                .settings
                .restore_content(&self.client, self.name())
                .await?;
            // Settings and document counts can take time. Read the alias again before moving it.
            let actions = self.promotion.swap_actions(&self.client).await?;
            self.client.update_aliases(&actions).await?;
        }
        self.promotion.finish_retirement(&self.client).await
    }

    pub async fn abort(&self) -> Result<(), Error> {
        let pending = self.promotion.pending_marker();
        let aborted = marker(".sigmie-rebuild-aborted", self.name());
        match self
            .client
            .update_aliases(&[
                remove_alias(self.name(), &pending),
                add_alias(self.name(), &aborted, json!({"is_hidden": true})),
            ])
            .await
        {
            Err(error) if error.kind() == Some("index_not_found_exception") => return Ok(()),
            Err(error) if error.kind() == Some("aliases_not_found_exception") => {}
            // Elasticsearch 7 reports a failed must_exist removal as a missing resource.
            Err(error)
                if error.kind() == Some("resource_not_found_exception")
                    && error.reason() == Some(format!("required alias [{pending}] does not exist").as_str()) => {}
            result => result?,
        }
        self.client.remove_marked_index(self.name(), &aborted).await
    }
}

fn names(value: &Value) -> Result<Vec<String>, Error> {
    let list = value
        .as_array()
        .ok_or(Error::InvalidResponse("expected rebuild target list"))?;
    let mut names = Vec::with_capacity(list.len());
    for name in list {
        let name = name
            .as_str()
            .ok_or(Error::InvalidResponse("invalid rebuild target name"))?;
        literal_name(name).map_err(|_| Error::InvalidResponse("invalid rebuild target name"))?;
        names.push(name.into());
    }
    names.sort_unstable();
    names.dedup();
    Ok(names)
}

pub(super) fn deferred_blocks(value: Option<&Value>) -> Result<Vec<String>, Error> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let blocks = value
        .as_array()
        .ok_or(Error::InvalidResponse("expected deferred index block list"))?;
    blocks
        .iter()
        .map(|block| {
            let block = block
                .as_str()
                .ok_or(Error::InvalidResponse("invalid deferred index block"))?;
            if !CONTENT_BLOCKS.contains(&block) && !METADATA_BLOCKS.contains(&block) {
                return Err(Error::InvalidResponse("invalid deferred index block"));
            }
            Ok(block.into())
        })
        .collect()
}
