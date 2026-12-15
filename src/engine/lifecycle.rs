use std::collections::BTreeMap;

use reqwest::Method;
use serde_json::{Map, Value, json};

use super::{
    AliasAction, Client, Collection, Error, IndexDefinition,
    definition::{CONTENT_BLOCKS, METADATA_BLOCKS, enabled, normalized_settings, unsigned, write_blocked},
    generation::{literal_name, marker, next_generation},
    transport::{Body, target},
};

/// Metadata for exactly one physical index.
#[derive(Clone, Debug)]
pub struct IndexMetadata {
    pub name: String,
    pub raw: Value,
}

impl IndexMetadata {
    pub fn get(&self, path: &str) -> Option<&Value> {
        super::response::response_value(&self.raw, path)
    }

    pub fn definition(&self) -> Result<IndexDefinition, Error> {
        IndexDefinition::new(&self.raw["settings"], &self.raw["mappings"])
    }
}

/// The live index behind an alias. Collections keep using the alias after cutover.
#[derive(Clone)]
pub struct ManagedIndex {
    pub(super) client: Client,
    pub(super) alias: String,
    pub(super) metadata: IndexMetadata,
}

impl ManagedIndex {
    pub fn alias(&self) -> &str {
        &self.alias
    }

    pub fn metadata(&self) -> &IndexMetadata {
        &self.metadata
    }

    pub fn collection(&self) -> Collection {
        let mut collection = self.client.collection(&self.alias).require_alias();
        let alias = &self.metadata.raw["aliases"][&self.alias];
        if let Some(routing) = alias
            .get("index_routing")
            .or_else(|| alias.get("routing"))
            .and_then(Value::as_str)
        {
            collection = collection.with_routing(routing);
        }
        collection
    }

    /// Analyze text with a named analyzer on this physical generation.
    pub async fn analyze(&self, text: &str, analyzer: &str) -> Result<Vec<String>, Error> {
        let response = self
            .client
            .analyze(&self.metadata.name, &json!({"analyzer": analyzer, "text": text}))
            .await?;
        response["tokens"]
            .as_array()
            .ok_or(Error::InvalidResponse("expected an array of analysis tokens"))?
            .iter()
            .map(|entry| {
                entry["token"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(Error::InvalidResponse("expected a token string"))
            })
            .collect()
    }

    /// Delete this generation after checking that its alias still points to it.
    pub async fn delete(self) -> Result<(), Error> {
        let current = self.client.promoted_index(&self.alias, &self.metadata.name).await?;
        let previous_uuid = &self.metadata.raw["settings"]["index"]["uuid"];
        if !previous_uuid.is_null() && &current.metadata.raw["settings"]["index"]["uuid"] != previous_uuid {
            return Err(lifecycle_error(format!("index '{}' was replaced", self.metadata.name)));
        }
        verify_index_aliases(&self.metadata.name, &current.metadata.raw, &self.alias, None)?;
        self.client.remove_deleted_index(&self.metadata.name).await
    }
}

impl Client {
    /// Resolve a physical name, date-math expression, or alias to one index.
    pub async fn resolve_index(&self, name: &str) -> Result<Option<IndexMetadata>, Error> {
        self.resolve_index_with_params(name, &[]).await
    }

    pub async fn resolve_index_with_params(
        &self,
        name: &str,
        params: &[(&str, &str)],
    ) -> Result<Option<IndexMetadata>, Error> {
        let Some(raw) = self.get_index_with_params(name, params).await? else {
            return Ok(None);
        };
        let mut entries = decode_indices(raw)?.into_iter();
        let Some((name, raw)) = entries.next() else {
            return Ok(None);
        };
        if entries.next().is_some() {
            return Err(lifecycle_error("index expression resolves to multiple indices"));
        }
        Ok(Some(IndexMetadata { name, raw }))
    }

    pub async fn managed_index(&self, alias: &str) -> Result<Option<ManagedIndex>, Error> {
        literal_name(alias)?;
        let Some(metadata) = self.resolve_index(alias).await? else {
            return Ok(None);
        };
        if !metadata.raw["aliases"][alias].is_object() {
            return Err(lifecycle_error(format!("'{alias}' is a physical index")));
        }
        Ok(Some(ManagedIndex {
            client: self.clone(),
            alias: alias.into(),
            metadata,
        }))
    }

    pub async fn create_managed_index(&self, alias: &str, definition: &IndexDefinition) -> Result<ManagedIndex, Error> {
        literal_name(alias)?;
        if self.index_exists(alias).await? {
            return Err(lifecycle_error(format!("'{alias}' is already in use")));
        }
        let name = next_generation(alias);
        self.put_index(
            &name,
            &json!({
                "settings": definition.create_settings(self.is_serverless()),
                "mappings": definition.mappings(),
                "aliases": {alias: {"is_write_index": true}},
            }),
        )
        .await?;
        self.promoted_index(alias, &name).await
    }

    pub async fn create_managed_index_if_absent(
        &self,
        alias: &str,
        definition: &IndexDefinition,
    ) -> Result<ManagedIndex, Error> {
        if let Some(index) = self.managed_index(alias).await? {
            return Ok(index);
        }
        match self.create_managed_index(alias, definition).await {
            Ok(index) => Ok(index),
            Err(error)
                if matches!(
                    error.kind(),
                    Some("illegal_state_exception" | "resource_already_exists_exception")
                ) || matches!(&error, Error::Lifecycle(_)) =>
            {
                self.managed_index(alias).await?.ok_or(error)
            }
            Err(error) => Err(error),
        }
    }

    /// Create an alias on first use, or copy its documents into a fresh generation.
    /// Retry with the same definition to resume an interrupted copy or retirement.
    pub async fn upsert_index(&self, alias: &str, definition: &IndexDefinition) -> Result<ManagedIndex, Error> {
        match self.managed_index(alias).await? {
            Some(mut index) => index.update(definition).await,
            None => self.create_managed_index(alias, definition).await,
        }
    }

    pub(super) async fn promoted_index(&self, alias: &str, name: &str) -> Result<ManagedIndex, Error> {
        self.managed_index(alias)
            .await?
            .filter(|index| index.metadata.name == name)
            .ok_or_else(|| lifecycle_error(format!("alias '{alias}' no longer points to '{name}'")))
    }

    pub(super) async fn alias_sources(&self, alias: &str) -> Result<BTreeMap<String, Value>, Error> {
        let Some(response) = self.get_alias(alias).await? else {
            return Ok(BTreeMap::new());
        };
        decode_indices(response)?
            .into_iter()
            .map(|(name, raw)| {
                let options = raw["aliases"][alias]
                    .as_object()
                    .ok_or(Error::InvalidResponse("expected alias options for the requested alias"))?;
                Ok((name, Value::Object(options.clone())))
            })
            .collect()
    }

    pub(super) async fn verify_sources(
        &self,
        names: &[String],
        alias: &str,
        owner: Option<&str>,
    ) -> Result<BTreeMap<String, Value>, Error> {
        if names.is_empty() {
            return Ok(BTreeMap::new());
        }
        let indices = decode_indices(
            self.get_index(&names.join(","))
                .await?
                .ok_or_else(|| lifecycle_error("source indices are missing"))?,
        )?;
        for name in names {
            let raw = indices
                .get(name)
                .ok_or_else(|| lifecycle_error(format!("source index '{name}' is missing")))?;
            verify_index_aliases(name, raw, alias, owner)?;
        }
        Ok(indices)
    }

    pub(super) async fn remove_deleted_index(&self, name: &str) -> Result<(), Error> {
        match self.delete_index(name).await {
            Err(error) if error.kind() == Some("index_not_found_exception") => Ok(()),
            result => result,
        }
    }

    /// Apply a write block and wait for every shard to acknowledge it.
    pub async fn block_writes(&self, name: &str) -> Result<(), Error> {
        literal_name(name)?;
        let response = self
            .send(Method::PUT, &target(name, "_block/write")?, &[], Body::Empty)
            .await?;
        if response.json["acknowledged"] == true
            && (response.json["shards_acknowledged"] == true || response.json["indices"] == json!([]))
        {
            return Ok(());
        }
        Err(lifecycle_error(format!(
            "write block for '{name}' was not acknowledged by all shards"
        )))
    }

    pub async fn unblock_writes(&self, name: &str) -> Result<(), Error> {
        literal_name(name)?;
        self.put_index_settings(name, &json!({"index":{"blocks.write":false}}))
            .await
    }

    pub(super) async fn remove_marked_index(&self, name: &str, marker: &str) -> Result<(), Error> {
        self.remove_owned_index(name, marker, None).await
    }

    pub(super) async fn remove_owned_index(&self, name: &str, marker: &str, uuid: Option<&str>) -> Result<(), Error> {
        if self.owns_index(name, marker, uuid).await? {
            self.remove_deleted_index(name).await?;
        }
        Ok(())
    }

    pub(super) async fn owns_index(&self, name: &str, marker: &str, uuid: Option<&str>) -> Result<bool, Error> {
        let Some(raw) = self
            .get_index_with_params(name, &[("ignore_unavailable", "true")])
            .await?
        else {
            return Ok(false);
        };
        let Some(raw) = raw.get(name) else {
            return Ok(false);
        };
        let aliases = raw["aliases"]
            .as_object()
            .ok_or(Error::InvalidResponse("expected aliases for index cleanup"))?;
        let Some(options) = aliases.get(marker) else {
            return Ok(false);
        };
        if uuid.is_some_and(|uuid| raw["settings"]["index"]["uuid"] != uuid || options["is_hidden"] != true) {
            return Ok(false);
        }
        if aliases.len() != 1 {
            return Err(lifecycle_error(format!(
                "index '{name}' gained another alias before cleanup"
            )));
        }
        Ok(true)
    }
}

fn verify_index_aliases(name: &str, raw: &Value, alias: &str, owner: Option<&str>) -> Result<(), Error> {
    let aliases = raw["aliases"]
        .as_object()
        .ok_or(Error::InvalidResponse("expected source index aliases"))?;
    if !aliases.contains_key(alias) || owner.is_some_and(|owner| !aliases.contains_key(owner)) {
        return Err(lifecycle_error(format!(
            "source index '{name}' lost its lifecycle alias"
        )));
    }
    if let Some(other) = aliases
        .keys()
        .find(|other| other.as_str() != alias && Some(other.as_str()) != owner)
    {
        return Err(lifecycle_error(format!("index '{name}' also serves alias '{other}'")));
    }
    Ok(())
}

pub(super) fn decode_indices(value: Value) -> Result<BTreeMap<String, Value>, Error> {
    let Value::Object(entries) = value else {
        return Err(Error::InvalidResponse("expected index metadata"));
    };
    entries
        .into_iter()
        .map(|(name, raw)| {
            literal_name(&name).map_err(|_| Error::InvalidResponse("invalid physical index name"))?;
            if !raw.is_object() {
                return Err(Error::InvalidResponse("expected a physical index metadata object"));
            }
            Ok((name, raw))
        })
        .collect()
}

#[derive(Clone, Debug)]
pub(super) struct RestoreSettings {
    pub(super) replicas: Option<u64>,
    pub(super) refresh: String,
    pub(super) blocks: Vec<String>,
    pub(super) final_pipeline: Option<String>,
}

impl RestoreSettings {
    pub(super) fn prepare(
        definition: &IndexDefinition,
        serverless: bool,
        rebuilding: bool,
    ) -> (Self, Map<String, Value>) {
        let mut settings = definition.create_settings(serverless);
        let replicas = (!serverless).then(|| settings.get("number_of_replicas").and_then(unsigned).unwrap_or(2));
        let refresh = settings
            .get("refresh_interval")
            .filter(|value| !value.is_null())
            .map(setting_text);
        if rebuilding || refresh.is_none() {
            settings.insert("refresh_interval".into(), json!("-1"));
        }
        if let Some(replicas) = replicas {
            let required = settings.get("write.wait_for_active_shards").unwrap_or(&Value::Null);
            let bulk_replicas = if required == "all" || unsigned(required).is_some_and(|copies| copies > 1) {
                replicas
            } else {
                0
            };
            settings.insert("number_of_replicas".into(), json!(bulk_replicas));
        }

        let blocks = CONTENT_BLOCKS
            .into_iter()
            .chain(METADATA_BLOCKS)
            .filter(|block| settings.get(*block).is_some_and(enabled))
            .map(str::to_owned)
            .collect::<Vec<_>>();
        for block in &blocks {
            settings.insert(block.clone(), json!(false));
        }

        (
            Self {
                replicas,
                refresh: refresh.unwrap_or_else(|| if serverless { "5s".into() } else { "1s".into() }),
                blocks,
                final_pipeline: None,
            },
            settings,
        )
    }

    pub(super) async fn restore_content(&self, client: &Client, name: &str) -> Result<(), Error> {
        let mut settings = Map::new();
        settings.insert("refresh_interval".into(), json!(self.refresh));
        if let Some(replicas) = self.replicas.filter(|_| !client.is_serverless()) {
            settings.insert("number_of_replicas".into(), json!(replicas));
        }
        if let Some(pipeline) = &self.final_pipeline {
            settings.insert("final_pipeline".into(), json!(pipeline));
        }
        for block in self
            .blocks
            .iter()
            .filter(|block| CONTENT_BLOCKS.contains(&block.as_str()))
        {
            settings.insert(block.clone(), json!(true));
        }
        client.put_index_settings(name, &Value::Object(settings)).await
    }

    async fn restore_metadata(&self, client: &Client, index: &mut ManagedIndex) -> Result<(), Error> {
        let blocks = self
            .blocks
            .iter()
            .filter(|block| METADATA_BLOCKS.contains(&block.as_str()))
            .map(|block| (block.clone(), json!(true)))
            .collect::<Map<_, _>>();
        if blocks.is_empty() {
            return Ok(());
        }
        let current = normalized_settings(&index.metadata.raw["settings"]);
        if blocks.keys().any(|block| !current.get(block).is_some_and(enabled)) {
            client
                .put_index_settings(&index.metadata.name, &json!({"index": blocks}))
                .await?;
        }
        for block in blocks.keys() {
            let name = block
                .strip_prefix("blocks.")
                .expect("metadata blocks are index block settings");
            index.metadata.raw["settings"]["index"]["blocks"][name] = json!("true");
        }
        Ok(())
    }
}

pub(super) fn setting_text(value: &Value) -> String {
    value.as_str().map_or_else(|| value.to_string(), str::to_owned)
}

#[derive(Clone)]
pub(super) enum PromotionGuard {
    Rebuild {
        fill_routing: Option<String>,
    },
    Update,
    BlockingUpdate {
        source_uuid: String,
        destination_uuid: String,
        fence: UpdateFence,
    },
    ExternalUpdate {
        owner: String,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum UpdateFence {
    Physical,
    LegacyAlias,
    AliasOnly,
}

impl UpdateFence {
    pub(super) fn copy_alias(self, destination: &str, uuid: &str) -> Option<String> {
        let prefix = match self {
            Self::Physical => return None,
            Self::LegacyAlias => ".sigmie-update-copy",
            // Both engines accept uppercase in aliases and require lowercase index names.
            Self::AliasOnly => ".sigmie-update-copy-A",
        };
        Some(marker(prefix, &format!("{destination}\0{uuid}")))
    }
}

#[derive(Clone)]
pub(super) struct Promotion {
    pub(super) sources: Vec<String>,
    pub(super) destination: String,
    pub(super) old_alias: String,
    pub(super) new_alias: String,
    pub(super) settings: RestoreSettings,
    pub(super) guard: PromotionGuard,
}

impl Promotion {
    pub(super) fn pending_marker(&self) -> String {
        match &self.guard {
            PromotionGuard::Rebuild { .. } => pending_marker(&self.destination),
            PromotionGuard::Update | PromotionGuard::BlockingUpdate { .. } | PromotionGuard::ExternalUpdate { .. } => {
                update_lock(&self.sources[0])
            }
        }
    }

    pub(super) fn owner(&self) -> Option<String> {
        match &self.guard {
            PromotionGuard::Update => Some(source_marker(&self.destination)),
            PromotionGuard::BlockingUpdate { .. } => Some(blocking_source_marker(&self.destination)),
            PromotionGuard::ExternalUpdate { owner } => Some(owner.clone()),
            PromotionGuard::Rebuild { .. } => None,
        }
    }

    pub(super) fn copy_alias(&self) -> Option<String> {
        match &self.guard {
            PromotionGuard::BlockingUpdate {
                destination_uuid,
                fence,
                ..
            } => fence.copy_alias(&self.destination, destination_uuid),
            _ => None,
        }
    }

    pub(super) async fn is_live(&self, client: &Client) -> Result<bool, Error> {
        let live = client.alias_sources(&self.new_alias).await?;
        Ok(live.len() == 1 && live.contains_key(&self.destination))
    }

    pub(super) async fn swap_actions(&self, client: &Client) -> Result<Vec<AliasAction>, Error> {
        let current = client.alias_sources(&self.old_alias).await?;
        if !current.keys().eq(self.sources.iter()) {
            return Err(lifecycle_error(format!(
                "alias '{}' changed before cutover",
                self.old_alias
            )));
        }
        if self.new_alias != self.old_alias && !client.alias_sources(&self.new_alias).await?.is_empty() {
            return Err(lifecycle_error(format!("alias '{}' is already in use", self.new_alias)));
        }

        let owner = self.owner();
        let sources = client
            .verify_sources(&self.sources, &self.old_alias, owner.as_deref())
            .await?;
        if let PromotionGuard::BlockingUpdate { source_uuid, .. } = &self.guard {
            let source = &sources[&self.sources[0]];
            if source["settings"]["index"]["uuid"] != *source_uuid || !write_blocked(source) {
                return Err(lifecycle_error("source changed or lost its write block before cutover"));
            }
            self.verify_copy_target(client).await?;
        }
        let options = cutover_options(current.values())?;
        if let PromotionGuard::Rebuild { fill_routing } = &self.guard
            && options["index_routing"].as_str() != fill_routing.as_deref()
        {
            return Err(lifecycle_error(
                "alias index routing changed while the rebuild was being filled",
            ));
        }

        let retired = retired_marker(&self.destination);
        let mut actions = Vec::new();
        for source in &self.sources {
            actions.push(remove_alias(source, &self.old_alias));
            if let Some(owner) = &owner {
                actions.push(remove_alias(source, owner));
            }
        }
        actions.push(remove_alias(&self.destination, &self.pending_marker()));
        if let Some(copy_alias) = self.copy_alias() {
            actions.push(remove_alias(&self.destination, &copy_alias));
        }
        actions.push(add_alias(&self.destination, &self.new_alias, options));
        if matches!(self.guard, PromotionGuard::BlockingUpdate { .. }) {
            actions.push(add_alias(
                &self.destination,
                &self.finish_marker(),
                json!({"is_hidden": true}),
            ));
        }
        for source in &self.sources {
            actions.push(add_alias(source, &retired, json!({"is_hidden": true})));
        }
        Ok(actions)
    }

    pub(super) async fn finish_retirement(&self, client: &Client) -> Result<ManagedIndex, Error> {
        let retired = retired_marker(&self.destination);
        if let PromotionGuard::BlockingUpdate {
            source_uuid,
            destination_uuid,
            ..
        } = &self.guard
        {
            let mut index = self.promoted_destination(client, destination_uuid).await?;
            let finish = self.finish_marker();
            let retire_after_restore = self
                .settings
                .blocks
                .iter()
                .any(|block| METADATA_BLOCKS.contains(&block.as_str()));
            let finishing = index.metadata.raw["aliases"].get(&finish).is_some();
            if let Some(options) = index.metadata.raw["aliases"].get(&finish) {
                if options["is_hidden"] != true {
                    return Err(lifecycle_error("update retirement marker is not hidden"));
                }
                verify_index_aliases(&self.destination, &index.metadata.raw, &self.new_alias, Some(&finish))?;
                if !retire_after_restore {
                    client
                        .remove_owned_index(&self.sources[0], &retired, Some(source_uuid))
                        .await?;
                }
                client
                    .update_aliases(&[remove_alias(&self.destination, &finish)])
                    .await?;
                index = self.promoted_destination(client, destination_uuid).await?;
            }
            verify_index_aliases(&self.destination, &index.metadata.raw, &self.new_alias, None)?;
            if retire_after_restore {
                // Metadata blocks prevent alias edits. Keep the retired source as the
                // recovery marker after removing the finish alias.
                let source = &self.sources[0];
                let pending = client.owns_index(source, &retired, Some(source_uuid)).await?;
                if finishing || pending {
                    self.settings.restore_metadata(client, &mut index).await?;
                }
                if pending {
                    client.remove_owned_index(source, &retired, Some(source_uuid)).await?;
                }
            }
            return Ok(index);
        }
        for source in &self.sources {
            if source != &self.destination {
                client.remove_marked_index(source, &retired).await?;
            }
        }
        let mut index = client.promoted_index(&self.new_alias, &self.destination).await?;
        self.settings.restore_metadata(client, &mut index).await?;
        Ok(index)
    }

    async fn promoted_destination(&self, client: &Client, uuid: &str) -> Result<ManagedIndex, Error> {
        let index = client.promoted_index(&self.new_alias, &self.destination).await?;
        if index.metadata.raw["settings"]["index"]["uuid"] != uuid {
            return Err(lifecycle_error("promoted update destination was replaced"));
        }
        Ok(index)
    }

    fn finish_marker(&self) -> String {
        update_finish(&self.destination)
    }

    pub(super) async fn verify_copy_target(&self, client: &Client) -> Result<IndexMetadata, Error> {
        let lock = self.pending_marker();
        let target = client
            .resolve_index(&lock)
            .await?
            .ok_or_else(|| lifecycle_error("update lost its destination lock"))?;
        self.check_copy_target(&target)?;
        Ok(target)
    }

    pub(super) fn check_copy_target(&self, target: &IndexMetadata) -> Result<(), Error> {
        if target.name != self.destination {
            return Err(lifecycle_error("update lost its destination lock"));
        }
        if let PromotionGuard::BlockingUpdate { destination_uuid, .. } = &self.guard
            && target.raw["settings"]["index"]["uuid"] != *destination_uuid
        {
            return Err(lifecycle_error("update destination was replaced"));
        }
        let aliases = target.raw["aliases"]
            .as_object()
            .ok_or(Error::InvalidResponse("expected update destination aliases"))?;
        let write_alias = |alias: &str| {
            aliases
                .get(alias)
                .is_some_and(|options| options["is_write_index"] == true && options["is_hidden"] == true)
        };
        let copy_alias = self.copy_alias();
        if aliases.len() != 1 + usize::from(copy_alias.is_some())
            || !write_alias(&self.pending_marker())
            || copy_alias.is_some_and(|alias| !write_alias(&alias))
        {
            return Err(lifecycle_error("update destination has different alias ownership"));
        }
        Ok(())
    }
}

fn cutover_options<'a>(options: impl ExactSizeIterator<Item = &'a Value>) -> Result<Value, Error> {
    let len = options.len();
    let mut write_index = len == 0;
    let mut alias_options: Option<Value> = None;
    for options in options {
        let mut options = options.clone();
        let map = options.as_object_mut().expect("alias options were decoded");
        write_index |= map
            .remove("is_write_index")
            .and_then(|value| value.as_bool())
            .unwrap_or(len == 1);
        if let Some(first) = &alias_options {
            if comparable_options(first) != comparable_options(&options) {
                return Err(lifecycle_error(
                    "source indices have different alias filters or routing",
                ));
            }
        } else {
            alias_options = Some(options);
        }
    }
    let mut options = alias_options.unwrap_or_else(|| json!({}));
    options["is_write_index"] = json!(write_index);
    Ok(options)
}

fn comparable_options(options: &Value) -> Value {
    let mut options = options.clone();
    if options["is_hidden"] == false {
        options
            .as_object_mut()
            .expect("alias options were decoded")
            .remove("is_hidden");
    }
    if let Some(routes) = options["search_routing"].as_str() {
        let routes = routes.split(',').collect::<std::collections::BTreeSet<_>>();
        options["search_routing"] = json!(routes.into_iter().collect::<Vec<_>>().join(","));
    }
    options
}

pub(super) fn lifecycle_error(message: impl Into<String>) -> Error {
    Error::Lifecycle(message.into())
}

pub(super) fn pending_marker(name: &str) -> String {
    marker(".sigmie-rebuild-pending", name)
}

pub(super) fn update_lock(name: &str) -> String {
    marker(".sigmie-update-lock", name)
}

pub(super) fn update_finish(name: &str) -> String {
    marker(".sigmie-update-finish", name)
}

pub(super) fn retired_marker(name: &str) -> String {
    marker(".sigmie-retired", name)
}

pub(super) fn source_marker(name: &str) -> String {
    marker(".sigmie-update-source", name)
}

pub(super) const BLOCKING_SOURCE_PREFIX: &str = ".sigmie-update-blocking";

fn blocking_source_marker(name: &str) -> String {
    marker(BLOCKING_SOURCE_PREFIX, name)
}

pub(super) fn add_alias(index: &str, alias: &str, options: Value) -> AliasAction {
    AliasAction::Add {
        index: index.into(),
        alias: alias.into(),
        options,
    }
}

pub(super) fn remove_alias(index: &str, alias: &str) -> AliasAction {
    AliasAction::Remove {
        index: index.into(),
        alias: alias.into(),
        must_exist: Some(true),
    }
}

pub(super) fn recovery_error(cause: Error, recovery: Error) -> Error {
    Error::LifecycleRecovery {
        cause: Box::new(cause),
        recovery: Box::new(recovery),
    }
}
