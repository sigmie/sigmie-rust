use reqwest::Method;
use serde_json::{Value, json};

use super::{
    Client, Error, IndexDefinition, IndexMetadata, ManagedIndex,
    definition::{METADATA_BLOCKS, UPDATE_RECORD, enabled, normalized_settings, unsigned, write_blocked},
    generation::{generation_prefix, literal_name, marker, next_generation},
    lifecycle::{
        BLOCKING_SOURCE_PREFIX, Promotion, PromotionGuard, RestoreSettings, add_alias, decode_indices, lifecycle_error,
        recovery_error, remove_alias, source_marker, update_finish, update_lock,
    },
    rebuild::deferred_blocks,
    transport::{Body, target},
};

struct UpdateCopy {
    promotion: Promotion,
    source_was_write_blocked: bool,
    block_requested: bool,
    batch_size: u64,
}

struct PreviousCopy {
    promotion: Promotion,
    source_was_write_blocked: bool,
}

enum RecoveredCopy {
    Prepare(Option<PreviousCopy>),
    Poll(IndexUpdateTask),
    Promote(IndexUpdateTask),
}

enum TaskProgress {
    Running,
    Complete,
    Failed(Error),
}

/// A reindex task and the state needed to finish its alias cutover.
pub struct IndexUpdateTask {
    client: Client,
    promotion: Promotion,
    source_was_write_blocked: bool,
    task: String,
}

impl ManagedIndex {
    pub async fn update(&mut self, definition: &IndexDefinition) -> Result<Self, Error> {
        let alias = self.alias.clone();
        self.update_as(&alias, definition).await
    }

    /// Copy the current generation and optionally rename its alias in the cutover request.
    /// Retry an interrupted update with the same alias and definition to resume its copy or cutover.
    pub async fn update_as(&mut self, alias: &str, definition: &IndexDefinition) -> Result<Self, Error> {
        update_alias_name(alias)?;
        let definition_id = definition_id(definition);
        let mut next = self
            .recover_update(alias, &definition_id)
            .await?
            .unwrap_or(RecoveredCopy::Prepare(None));
        let mut recovered_loss = false;
        let updated = 'copy: loop {
            let task = match next {
                RecoveredCopy::Promote(task) => break task.promote().await?,
                RecoveredCopy::Poll(task) => task,
                RecoveredCopy::Prepare(previous) => {
                    let copy = self
                        .prepare_copy(alias, definition, Some(&definition_id), previous.as_ref())
                        .await?;
                    match copy.submit(&self.client).await {
                        Ok(task) => {
                            task.record_with_retry(&definition_id, false).await?;
                            task
                        }
                        Err(error) if submission_rejected(&error) => {
                            return Err(copy.rollback(&self.client, error).await);
                        }
                        Err(_) if !recovered_loss => {
                            recovered_loss = true;
                            next = RecoveredCopy::Prepare(Some(copy.previous()));
                            continue;
                        }
                        Err(error) => return Err(error),
                    }
                }
            };
            loop {
                match task.observe(true).await {
                    Ok(TaskProgress::Running) => {}
                    Ok(TaskProgress::Complete) => {
                        task.record_with_retry(&definition_id, true).await?;
                        break 'copy task.promote().await?;
                    }
                    Ok(TaskProgress::Failed(error)) => return Err(task.rollback(error).await),
                    Err(error) if !recovered_loss && task_result_missing(&error) => {
                        recovered_loss = true;
                        next = RecoveredCopy::Prepare(Some(task.previous()));
                        continue 'copy;
                    }
                    Err(error) => return Err(error),
                }
            }
        };
        *self = updated.clone();
        Ok(updated)
    }

    pub async fn start_update(&self, definition: &IndexDefinition) -> Result<IndexUpdateTask, Error> {
        self.start_update_as(&self.alias, definition).await
    }

    pub async fn start_update_as(&self, alias: &str, definition: &IndexDefinition) -> Result<IndexUpdateTask, Error> {
        let copy = self.prepare_copy(alias, definition, None, None).await?;
        match copy.submit(&self.client).await {
            Err(error) if submission_rejected(&error) => Err(copy.rollback(&self.client, error).await),
            result => result,
        }
    }

    async fn recover_update(&self, alias: &str, definition_id: &str) -> Result<Option<RecoveredCopy>, Error> {
        let current = self.client.managed_index(&self.alias).await?;
        if let Some(current) = &current {
            let source = &current.metadata;
            let aliases = source.raw["aliases"]
                .as_object()
                .ok_or(Error::InvalidResponse("expected source index aliases"))?;
            if aliases.keys().any(|name| name.starts_with(BLOCKING_SOURCE_PREFIX)) {
                let destination = self
                    .client
                    .resolve_index(&update_lock(&source.name))
                    .await?
                    .ok_or_else(|| lifecycle_error("source is owned by an update without a recoverable lock"))?;
                let record = UpdateRecord::read(&self.client, &destination, definition_id)?;
                let previous = match &record {
                    Some(record) => record.previous(),
                    None => {
                        let prefix = format!("{}_", generation_prefix(alias));
                        if !destination.name.strip_prefix(&prefix).is_some_and(|suffix| {
                            suffix.len() == 20 && suffix.bytes().all(|byte| byte.is_ascii_digit())
                        }) {
                            return Err(lifecycle_error("unrecorded update belongs to a different alias"));
                        }
                        PreviousCopy {
                            promotion: Promotion {
                                sources: vec![source.name.clone()],
                                destination: destination.name.clone(),
                                old_alias: self.alias.clone(),
                                new_alias: alias.into(),
                                settings: RestoreSettings {
                                    replicas: None,
                                    refresh: String::new(),
                                    blocks: Vec::new(),
                                    final_pipeline: None,
                                },
                                guard: PromotionGuard::BlockingUpdate {
                                    source_uuid: index_uuid(&source.raw)?.into(),
                                    destination_uuid: index_uuid(&destination.raw)?.into(),
                                    fenced: false,
                                },
                            },
                            // Earlier clients recorded this after submission. Preserve an unknown original block.
                            source_was_write_blocked: write_blocked(&source.raw),
                        }
                    }
                };
                let promotion = &previous.promotion;
                let owner = promotion.owner().expect("blocking update has a source owner");
                if promotion.sources[0] != source.name
                    || promotion.old_alias != self.alias
                    || promotion.new_alias != alias
                    || aliases.len() != 2
                    || !aliases.get(&owner).is_some_and(|options| options["is_hidden"] == true)
                    || !matches_source(promotion, &source.raw)
                    || self.metadata.name != source.name
                    || !matches_source(promotion, &self.metadata.raw)
                {
                    return Err(lifecycle_error("source is owned by a different index update"));
                }
                promotion.check_copy_target(&destination)?;
                return match record {
                    Some(record) if record.ready => {
                        if !write_blocked(&source.raw) {
                            return Err(lifecycle_error("source lost its write block before cutover"));
                        }
                        Ok(Some(RecoveredCopy::Promote(record.into_task(&self.client))))
                    }
                    Some(record)
                        if record.task.is_some() && promotion.copy_alias().is_some() && write_blocked(&source.raw) =>
                    {
                        Ok(Some(RecoveredCopy::Poll(record.into_task(&self.client))))
                    }
                    _ => Ok(Some(RecoveredCopy::Prepare(Some(previous)))),
                };
            }
        }

        let destination = if alias == self.alias {
            current
        } else {
            self.client.managed_index(alias).await?
        };
        let Some(destination) = destination else {
            return Ok(None);
        };
        let raw = &destination.metadata.raw;
        if raw["aliases"].get(update_finish(&destination.metadata.name)).is_none() && !pending_metadata_restore(raw) {
            return Ok(None);
        }
        let record = UpdateRecord::read(&self.client, &destination.metadata, definition_id)?
            .ok_or_else(|| lifecycle_error("live update has no recovery record"))?;
        let promotion = &record.promotion;
        let matches_handle = if self.metadata.name == promotion.destination {
            index_uuid(&self.metadata.raw)? == index_uuid(raw)?
        } else {
            promotion.old_alias == self.alias
                && self.metadata.name == promotion.sources[0]
                && matches_source(promotion, &self.metadata.raw)
        };
        if !record.ready || promotion.new_alias != alias || !matches_handle {
            return Err(lifecycle_error("live generation is owned by a different index update"));
        }
        Ok(Some(RecoveredCopy::Promote(record.into_task(&self.client))))
    }

    async fn prepare_copy(
        &self,
        new_alias: &str,
        definition: &IndexDefinition,
        definition_id: Option<&str>,
        previous: Option<&PreviousCopy>,
    ) -> Result<UpdateCopy, Error> {
        update_alias_name(&self.alias)?;
        update_alias_name(new_alias)?;
        let source = &self.metadata.name;
        let previous_owner = previous.and_then(|previous| previous.promotion.owner());
        let sources = self
            .client
            .verify_sources(std::slice::from_ref(source), &self.alias, previous_owner.as_deref())
            .await?;
        let raw = &sources[source];
        if pending_metadata_restore(raw) {
            return Err(lifecycle_error("an earlier update is still restoring index settings"));
        }
        let previous_uuid = &self.metadata.raw["settings"]["index"]["uuid"];
        if !previous_uuid.is_null() && &raw["settings"]["index"]["uuid"] != previous_uuid {
            return Err(lifecycle_error(format!("source index '{source}' was replaced")));
        }
        verify_complete_source(&raw["mappings"]["_source"], source)?;
        let source_settings = normalized_settings(&raw["settings"]);
        let source_was_write_blocked = previous.map_or_else(
            || source_settings.get("blocks.write").is_some_and(enabled),
            |previous| previous.source_was_write_blocked,
        );
        let batch_size = source_settings
            .get("max_result_window")
            .and_then(unsigned)
            .unwrap_or(1000)
            .min(1000);
        if batch_size == 0 {
            return Err(lifecycle_error("source max_result_window is zero"));
        }
        if new_alias != self.alias && self.client.index_exists(new_alias).await? {
            return Err(lifecycle_error(format!("'{new_alias}' is already in use")));
        }

        if let Some(previous) = previous {
            previous.promotion.verify_copy_target(&self.client).await?;
        }
        let destination = next_generation(new_alias);
        let (settings, build_settings) = RestoreSettings::prepare(definition, self.client.is_serverless(), false);
        let guard = match definition_id {
            Some(_) => PromotionGuard::BlockingUpdate {
                source_uuid: index_uuid(raw)?.into(),
                destination_uuid: String::new(),
                fenced: true,
            },
            None => PromotionGuard::Update,
        };
        let lock = update_lock(source);
        let mut copy = UpdateCopy {
            promotion: Promotion {
                sources: vec![source.clone()],
                destination,
                old_alias: self.alias.clone(),
                new_alias: new_alias.into(),
                settings,
                guard,
            },
            source_was_write_blocked,
            block_requested: previous.is_some() && write_blocked(raw),
            batch_size,
        };
        let mut mappings = definition.mappings().clone();
        if let Some(definition_id) = definition_id {
            let record = recovery_record(&copy.promotion, source_was_write_blocked, definition_id, None, false);
            mappings["_meta"] = update_meta(&mappings, record)?;
        }
        let destination = &copy.promotion.destination;
        self.client
            .create_index(destination, &Value::Object(build_settings), &mappings)
            .await?;
        let build_state = if let PromotionGuard::BlockingUpdate { destination_uuid, .. } = &mut copy.promotion.guard {
            let response = self.client.get_index_settings(destination, false).await?;
            *destination_uuid = index_uuid(&response[destination])?.into();
            Some(response)
        } else {
            None
        };
        let owner = copy.promotion.owner().expect("managed update has a source owner");

        let mut actions = Vec::new();
        if let (Some(previous), Some(previous_owner)) = (previous, previous_owner) {
            actions.push(remove_alias(source, &previous_owner));
            actions.push(remove_alias(&previous.promotion.destination, &lock));
            if let Some(alias) = previous.promotion.copy_alias() {
                actions.push(remove_alias(&previous.promotion.destination, &alias));
                actions.push(add_alias(
                    &previous.promotion.destination,
                    &abandoned_marker(&previous.promotion),
                    json!({"is_hidden": true}),
                ));
            }
        }
        actions.push(add_alias(source, &owner, json!({"is_hidden": true})));
        actions.push(add_write_alias(destination, &lock));
        if let Some(alias) = copy.promotion.copy_alias() {
            actions.push(add_write_alias(destination, &alias));
        }
        let claim = self.client.update_aliases(&actions).await;
        if let Err(error) = claim {
            if matches!(error.status(), Some(400 | 404 | 409)) {
                if let Err(cleanup) = discard_unclaimed(&self.client, &copy.promotion).await {
                    return Err(recovery_error(error, cleanup));
                }
                return Err(error);
            }
            if previous.is_none() {
                return Err(copy.rollback(&self.client, error).await);
            }
            if copy.promotion.verify_copy_target(&self.client).await.is_err() {
                return Err(error);
            }
        }
        if previous.is_some() {
            clean_abandoned(&self.client, &copy.promotion).await?;
        }

        let prepared = async {
            let current = self
                .client
                .verify_sources(std::slice::from_ref(source), &self.alias, Some(&owner))
                .await?;
            if !previous_uuid.is_null() && &current[source]["settings"]["index"]["uuid"] != previous_uuid {
                return Err(lifecycle_error(format!("source index '{source}' was replaced")));
            }
            let source_settings = normalized_settings(&current[source]["settings"]);
            if definition_id.is_none() {
                copy.source_was_write_blocked = source_settings.get("blocks.write").is_some_and(enabled);
            }
            let destination = &copy.promotion.destination;
            if definition_id.is_some() {
                copy.promotion.verify_copy_target(&self.client).await?;
            }
            let response = match build_state {
                Some(response) => response,
                None => self.client.get_index_settings(destination, false).await?,
            };
            let settings = normalized_settings(&response[destination]["settings"]);
            if let Some(pipeline) = settings
                .get("final_pipeline")
                .and_then(Value::as_str)
                .filter(|pipeline| *pipeline != "_none")
            {
                let copy_alias = copy.promotion.copy_alias();
                let target = copy_alias.as_ref().unwrap_or(destination);
                self.client
                    .put_index_settings(target, &json!({"final_pipeline": "_none"}))
                    .await?;
                copy.promotion.settings.final_pipeline = Some(pipeline.into());
            }
            Ok(())
        }
        .await;
        if let Err(error) = prepared {
            return Err(copy.rollback(&self.client, error).await);
        }
        copy.block_requested = true;
        if let Err(error) = self.client.block_writes(&owner).await {
            return Err(copy.rollback(&self.client, error).await);
        }
        if let Err(error) = self.client.refresh(source).await {
            return Err(copy.rollback(&self.client, error).await);
        }
        Ok(copy)
    }
}

impl UpdateCopy {
    fn previous(&self) -> PreviousCopy {
        PreviousCopy {
            promotion: self.promotion.clone(),
            source_was_write_blocked: self.source_was_write_blocked,
        }
    }

    async fn submit(&self, client: &Client) -> Result<IndexUpdateTask, Error> {
        let alias = self.promotion.copy_alias();
        let result = client
            .copy_to(
                &self.promotion.sources[0],
                alias.as_ref().unwrap_or(&self.promotion.destination),
                false,
                Some("_none"),
                self.batch_size,
                alias.is_some(),
            )
            .await?;
        Ok(IndexUpdateTask {
            client: client.clone(),
            promotion: self.promotion.clone(),
            source_was_write_blocked: self.source_was_write_blocked,
            task: result["task"].as_str().expect("reindex validates the task ID").into(),
        })
    }

    async fn rollback(&self, client: &Client, cause: Error) -> Error {
        let unblock = self.block_requested && !self.source_was_write_blocked;
        match release_update(client, &self.promotion, unblock).await {
            Ok(()) => cause,
            Err(recovery) => recovery_error(cause, recovery),
        }
    }
}

struct UpdateRecord {
    promotion: Promotion,
    source_was_write_blocked: bool,
    task: Option<String>,
    ready: bool,
}

impl UpdateRecord {
    fn read(client: &Client, destination: &IndexMetadata, definition_id: &str) -> Result<Option<Self>, Error> {
        let record = &destination.raw["mappings"]["_meta"][UPDATE_RECORD];
        if record.is_null() {
            return Ok(None);
        }
        if record["definition"] != definition_id || record["owns_update_lock"] != true {
            return Err(lifecycle_error(
                "index update belongs to a different definition or owner",
            ));
        }
        let task = match &record["task"] {
            Value::Null => None,
            Value::String(task) if !task.is_empty() => Some(task.clone()),
            _ => return Err(Error::InvalidResponse("invalid recorded reindex task ID")),
        };
        let mut promotion = IndexUpdateTask::unpack_promotion(client, record, task.as_deref().unwrap_or_default())?;
        let source_uuid = record["source_uuid"]
            .as_str()
            .filter(|uuid| !uuid.is_empty())
            .ok_or(Error::InvalidResponse("expected update source UUID"))?;
        let fenced = match record["fenced"] {
            Value::Null => false,
            Value::Bool(fenced) => fenced,
            _ => return Err(Error::InvalidResponse("invalid update destination fence")),
        };
        let ready = record["ready"]
            .as_bool()
            .ok_or(Error::InvalidResponse("expected update copy state"))?;
        let destination_uuid = index_uuid(&destination.raw)?;
        let initial = fenced && task.is_none() && !ready && record["destination_uuid"].is_null();
        if promotion.destination != destination.name || (!initial && record["destination_uuid"] != destination_uuid) {
            return Err(lifecycle_error("update record refers to a different destination"));
        }
        if (ready || !fenced) && task.is_none() {
            return Err(Error::InvalidResponse("update record requires a reindex task ID"));
        }
        promotion.guard = PromotionGuard::BlockingUpdate {
            source_uuid: source_uuid.into(),
            destination_uuid: destination_uuid.into(),
            fenced,
        };
        let source_was_write_blocked = record["source_was_write_blocked"]
            .as_bool()
            .ok_or(Error::InvalidResponse("expected original source write block state"))?;
        Ok(Some(Self {
            promotion,
            source_was_write_blocked,
            task,
            ready,
        }))
    }

    fn previous(&self) -> PreviousCopy {
        PreviousCopy {
            promotion: self.promotion.clone(),
            source_was_write_blocked: self.source_was_write_blocked,
        }
    }

    fn into_task(self, client: &Client) -> IndexUpdateTask {
        IndexUpdateTask {
            client: client.clone(),
            promotion: self.promotion,
            source_was_write_blocked: self.source_was_write_blocked,
            task: self.task.expect("polling and promotion require a task"),
        }
    }
}

impl IndexUpdateTask {
    fn previous(&self) -> PreviousCopy {
        PreviousCopy {
            promotion: self.promotion.clone(),
            source_was_write_blocked: self.source_was_write_blocked,
        }
    }

    async fn record_with_retry(&self, definition_id: &str, ready: bool) -> Result<(), Error> {
        match self.record(definition_id, ready).await {
            Err(error) if lost_reply(&error) => self.record(definition_id, ready).await,
            result => result,
        }
    }

    async fn record(&self, definition_id: &str, ready: bool) -> Result<(), Error> {
        let destination = self.promotion.verify_copy_target(&self.client).await?;
        let current = &destination.raw["mappings"]["_meta"][UPDATE_RECORD];
        if current["task"] == self.task && (current["ready"] == true || !ready) {
            return Ok(());
        }
        let record = recovery_record(
            &self.promotion,
            self.source_was_write_blocked,
            definition_id,
            Some(&self.task),
            ready,
        );
        let meta = update_meta(&destination.raw["mappings"], record)?;
        let alias = self
            .promotion
            .copy_alias()
            .expect("only fenced copies record task progress");
        let path = target(&alias, "_mapping")?;
        let response = self
            .client
            .send(Method::PUT, &path, &[], Body::Json(&json!({"_meta": meta})))
            .await?;
        super::index::acknowledged(response)?;
        Ok(())
    }

    pub fn source(&self) -> &str {
        &self.promotion.sources[0]
    }

    pub fn destination(&self) -> &str {
        &self.promotion.destination
    }

    pub fn task_id(&self) -> &str {
        &self.task
    }

    /// Store the task and its cutover state for another process to resume.
    pub fn pack(&self) -> Value {
        let mut packed = pack_copy(&self.promotion, self.source_was_write_blocked);
        packed["task"] = json!(self.task);
        packed
    }

    /// Resume an existing reindex task. For tasks started outside a managed update,
    /// block source writes and refresh the source before copying all its documents.
    pub fn unpack(client: Client, packed: &Value) -> Result<Self, Error> {
        let task = packed["task"]
            .as_str()
            .filter(|task| !task.is_empty())
            .ok_or(Error::InvalidInput("packed update is missing its task ID"))?;
        let promotion = Self::unpack_promotion(&client, packed, task)?;
        Ok(Self {
            client,
            promotion,
            source_was_write_blocked: packed["source_was_write_blocked"] == true,
            task: task.into(),
        })
    }

    fn unpack_promotion(client: &Client, packed: &Value, task: &str) -> Result<Promotion, Error> {
        let get_name = |key| -> Result<String, Error> {
            let name = packed[key]
                .as_str()
                .ok_or(Error::InvalidInput("update task is missing an index or alias name"))?;
            literal_name(name)?;
            Ok(name.into())
        };
        let source = get_name("source")?;
        let destination = get_name("dest")?;
        let old_alias = get_name("old_alias")?;
        let new_alias = get_name("new_alias")?;
        if source == destination
            || source != source.to_lowercase()
            || destination != destination.to_lowercase()
            || [old_alias.as_str(), new_alias.as_str()]
                .iter()
                .any(|alias| *alias == source || *alias == destination)
        {
            return Err(Error::InvalidInput(
                "packed update requires distinct physical indices and separate aliases",
            ));
        }
        let guard = match packed["owns_update_lock"] {
            Value::Bool(true) => PromotionGuard::Update,
            Value::Bool(false) | Value::Null => PromotionGuard::ExternalUpdate {
                owner: marker(".sigmie-update-external", &format!("{task}\0{destination}")),
            },
            _ => return Err(Error::InvalidInput("invalid packed update lock ownership")),
        };
        update_alias_name(&old_alias)?;
        update_alias_name(&new_alias)?;
        let replicas = match &packed["requested_replicas"] {
            Value::Null => None,
            value => Some(unsigned(value).ok_or(Error::InvalidInput("invalid update replica count"))?),
        };
        let refresh = match &packed["requested_refresh"] {
            Value::Null => if client.is_serverless() { "5s" } else { "1s" }.into(),
            Value::String(refresh) => refresh.clone(),
            Value::Number(refresh) if refresh.is_i64() || refresh.is_u64() => refresh.to_string(),
            _ => return Err(Error::InvalidInput("invalid packed update refresh interval")),
        };
        let final_pipeline = packed["final_pipeline"].as_str().map(str::to_owned);
        let blocks = deferred_blocks(packed.get("deferred_blocks"))?;
        Ok(Promotion {
            sources: vec![source],
            destination,
            old_alias,
            new_alias,
            settings: RestoreSettings {
                replicas,
                refresh,
                blocks,
                final_pipeline,
            },
            guard,
        })
    }

    pub async fn is_completed(&self) -> Result<bool, Error> {
        self.poll(false).await
    }

    pub async fn finish(&self) -> Result<ManagedIndex, Error> {
        if self.promotion.is_live(&self.client).await? {
            return self.promotion.finish_retirement(&self.client).await;
        }
        if !self.is_completed().await? {
            return Err(lifecycle_error("index update is still running"));
        }
        self.promote().await
    }

    /// Long-poll using the engine's one-second task timeout, up to the supplied number of polls.
    pub async fn wait_and_finish(&self, max_polls: usize) -> Result<ManagedIndex, Error> {
        if self.promotion.is_live(&self.client).await? {
            return self.promotion.finish_retirement(&self.client).await;
        }
        for _ in 0..max_polls {
            match self.poll(true).await {
                Ok(true) => return self.promote().await,
                Ok(false) => {}
                Err(error) if error.status() == Some(404) && self.promotion.is_live(&self.client).await? => {
                    return self.promotion.finish_retirement(&self.client).await;
                }
                Err(error) => return Err(error),
            }
        }
        Err(lifecycle_error(format!(
            "index update is still running after {max_polls} polls"
        )))
    }

    async fn poll(&self, wait: bool) -> Result<bool, Error> {
        match self.observe(wait).await? {
            TaskProgress::Running => Ok(false),
            TaskProgress::Complete => Ok(true),
            TaskProgress::Failed(error) => Err(self.rollback(error).await),
        }
    }

    async fn observe(&self, wait: bool) -> Result<TaskProgress, Error> {
        let result = self.client.task_status(&self.task, wait).await;
        let result = match result {
            Ok(status) => status,
            Err(error)
                if matches!(&error, Error::Engine(engine)
                    if engine.payload["completed"] == true && self.matches_task(&engine.payload)) =>
            {
                return Ok(TaskProgress::Failed(error));
            }
            Err(error) if wait && (error.kind() == Some("timeout_exception") || error.status() == Some(408)) => {
                return Ok(TaskProgress::Running);
            }
            Err(error) => return Err(error),
        };
        if result["completed"] == false {
            return Ok(TaskProgress::Running);
        }
        if !self.matches_task(&result) {
            return Err(lifecycle_error(
                "completed reindex task does not match the packed physical indices",
            ));
        }
        let response = &result["response"];
        if self.promotion.copy_alias().is_some()
            && (response["failures"].as_array().is_none() || response["timed_out"].as_bool().is_none())
        {
            return Err(Error::InvalidResponse("completed reindex task has no result"));
        }
        Ok(match assert_copied(response) {
            Ok(()) => TaskProgress::Complete,
            Err(error) => TaskProgress::Failed(error),
        })
    }

    fn matches_task(&self, status: &Value) -> bool {
        let task = &status["task"];
        let alias = self.promotion.copy_alias();
        let destination = alias.as_deref().unwrap_or_else(|| self.destination());
        let expected = format!("reindex from [{}] to [{destination}]", self.source());
        task["action"] == "indices:data/write/reindex"
            && task["description"].as_str().is_some_and(|description| {
                // Elasticsearch 7 appends its default document type to the destination.
                description == expected || description.strip_suffix("[_doc]") == Some(expected.as_str())
            })
    }

    async fn promote(&self) -> Result<ManagedIndex, Error> {
        if !self.promotion.is_live(&self.client).await? {
            if let PromotionGuard::ExternalUpdate { owner } = &self.promotion.guard {
                self.claim_external_promotion(owner).await?;
            }
            let target = if matches!(self.promotion.guard, PromotionGuard::BlockingUpdate { .. }) {
                self.promotion.verify_copy_target(&self.client).await?;
                self.promotion
                    .copy_alias()
                    .unwrap_or_else(|| self.promotion.pending_marker())
            } else {
                self.destination().to_owned()
            };
            self.promotion.settings.restore_content(&self.client, &target).await?;
            let actions = match self.promotion.swap_actions(&self.client).await {
                Ok(actions) => actions,
                Err(error) => {
                    if matches!(self.promotion.guard, PromotionGuard::Update)
                        && self
                            .client
                            .alias_sources(&source_marker(self.destination()))
                            .await?
                            .is_empty()
                    {
                        return Err(self.rollback(error).await);
                    }
                    return Err(error);
                }
            };
            self.client.update_aliases(&actions).await?;
        }
        self.promotion.finish_retirement(&self.client).await
    }

    async fn rollback(&self, cause: Error) -> Error {
        let result = match &self.promotion.guard {
            PromotionGuard::Update | PromotionGuard::BlockingUpdate { .. } => {
                release_update(&self.client, &self.promotion, !self.source_was_write_blocked).await
            }
            PromotionGuard::ExternalUpdate { owner } if !self.source_was_write_blocked => {
                self.restore_external_writes(owner).await
            }
            _ => Ok(()),
        };
        match result {
            Ok(()) => cause,
            Err(recovery) => recovery_error(cause, recovery),
        }
    }

    async fn claim_external_promotion(&self, owner: &str) -> Result<(), Error> {
        let lock = update_lock(self.source());
        let destination = self
            .client
            .resolve_index(self.destination())
            .await?
            .filter(|index| index.name == self.destination())
            .ok_or_else(|| lifecycle_error("packed update destination is not a physical index"))?;
        let aliases = destination.raw["aliases"]
            .as_object()
            .ok_or(Error::InvalidResponse("expected destination index aliases"))?;
        let claimed = aliases.len() == 1 && aliases.get(&lock).is_some_and(|alias| alias["is_write_index"] == true);
        if !claimed && !aliases.is_empty() {
            return Err(lifecycle_error("packed update destination already serves an alias"));
        }
        let sources = self
            .client
            .verify_sources(
                &self.promotion.sources,
                &self.promotion.old_alias,
                claimed.then_some(owner),
            )
            .await?;
        let source = &sources[self.source()];
        verify_complete_source(&source["mappings"]["_source"], self.source())?;
        if !write_blocked(source) {
            return Err(lifecycle_error(
                "source writes must stay blocked until an external update is promoted",
            ));
        }
        if !claimed {
            self.client.refresh(self.destination()).await?;
            if self.client.count(self.source(), None).await? != self.client.count(self.destination(), None).await? {
                return Err(lifecycle_error(
                    "external reindex did not copy the full source document count",
                ));
            }
            self.claim_external_lock(owner, self.destination(), &lock).await?;
            let sources = self
                .client
                .verify_sources(&self.promotion.sources, &self.promotion.old_alias, Some(owner))
                .await?;
            if !write_blocked(&sources[self.source()]) {
                return Err(lifecycle_error(
                    "source writes reopened before the external update could claim its lock",
                ));
            }
        }
        Ok(())
    }

    async fn restore_external_writes(&self, owner: &str) -> Result<(), Error> {
        let source = self.source();
        let lock = update_lock(source);
        let Some(index) = self
            .client
            .resolve_index(source)
            .await?
            .filter(|index| index.name == source)
        else {
            return Ok(());
        };
        let aliases = index.raw["aliases"]
            .as_object()
            .ok_or(Error::InvalidResponse("expected source index aliases"))?;
        let claimed = aliases.len() == 3 && aliases.contains_key(owner) && aliases.contains_key(&lock);
        if !aliases.contains_key(&self.promotion.old_alias)
            || (!claimed && (aliases.len() != 1 || !write_blocked(&index.raw)))
        {
            return Ok(());
        }
        if !claimed {
            // The source is distinct from every managed update's destination.
            // Reserving its lock here prevents a managed job from blocking writes
            // between the ownership check and the settings change.
            self.claim_external_lock(owner, source, &lock).await?;
        }
        self.client.unblock_writes(owner).await?;
        self.client
            .update_aliases(&[remove_alias(source, owner), remove_alias(source, &lock)])
            .await
    }

    async fn claim_external_lock(&self, owner: &str, lock_index: &str, lock: &str) -> Result<(), Error> {
        self.client
            .update_aliases(&[
                add_alias(self.source(), owner, json!({"is_hidden": true})),
                add_alias(lock_index, lock, json!({"is_hidden": true, "is_write_index": true})),
            ])
            .await
    }
}

fn pack_copy(promotion: &Promotion, source_was_write_blocked: bool) -> Value {
    let mut packed = json!({
        "source": promotion.sources[0],
        "dest": promotion.destination,
        "old_alias": promotion.old_alias,
        "new_alias": promotion.new_alias,
        "requested_replicas": promotion.settings.replicas,
        "requested_refresh": promotion.settings.refresh,
        "deferred_blocks": promotion.settings.blocks,
        "final_pipeline": promotion.settings.final_pipeline,
        "source_was_write_blocked": source_was_write_blocked,
    });
    if matches!(
        promotion.guard,
        PromotionGuard::Update | PromotionGuard::BlockingUpdate { .. }
    ) {
        packed["owns_update_lock"] = json!(true);
    }
    packed
}

fn recovery_record(
    promotion: &Promotion,
    source_was_write_blocked: bool,
    definition_id: &str,
    task: Option<&str>,
    ready: bool,
) -> Value {
    let PromotionGuard::BlockingUpdate {
        source_uuid,
        destination_uuid,
        fenced,
    } = &promotion.guard
    else {
        unreachable!("only blocking updates write a recovery record");
    };
    let mut record = pack_copy(promotion, source_was_write_blocked);
    record["definition"] = json!(definition_id);
    record["source_uuid"] = json!(source_uuid);
    record["fenced"] = json!(fenced);
    record["ready"] = json!(ready);
    if let Some(task) = task {
        record["task"] = json!(task);
        record["destination_uuid"] = json!(destination_uuid);
    }
    record
}

fn update_meta(mapping: &Value, record: Value) -> Result<Value, Error> {
    let mut meta = match &mapping["_meta"] {
        Value::Null => serde_json::Map::new(),
        Value::Object(meta) => meta.clone(),
        _ => return Err(Error::InvalidInput("expected an index mapping metadata object")),
    };
    meta.insert(UPDATE_RECORD.into(), record);
    Ok(Value::Object(meta))
}

fn matches_source(promotion: &Promotion, raw: &Value) -> bool {
    matches!(&promotion.guard, PromotionGuard::BlockingUpdate { source_uuid, .. }
        if raw["settings"]["index"]["uuid"] == *source_uuid)
}

fn add_write_alias(index: &str, alias: &str) -> super::AliasAction {
    add_alias(index, alias, json!({"is_hidden": true, "is_write_index": true}))
}

fn abandoned_marker(promotion: &Promotion) -> String {
    let PromotionGuard::BlockingUpdate { source_uuid, .. } = &promotion.guard else {
        unreachable!("only blocking updates replace copy destinations");
    };
    marker(".sigmie-update-abandoned", source_uuid)
}

async fn discard_unclaimed(client: &Client, promotion: &Promotion) -> Result<(), Error> {
    let PromotionGuard::BlockingUpdate { destination_uuid, .. } = &promotion.guard else {
        return Ok(());
    };
    let Some(index) = client.resolve_index(&promotion.destination).await? else {
        return Ok(());
    };
    if index.name == promotion.destination
        && index_uuid(&index.raw)? == destination_uuid
        && index.raw["aliases"].as_object().is_some_and(serde_json::Map::is_empty)
    {
        client.remove_deleted_index(&index.name).await?;
    }
    Ok(())
}

async fn clean_abandoned(client: &Client, promotion: &Promotion) -> Result<(), Error> {
    let abandoned = abandoned_marker(promotion);
    let Some(indices) = client.get_index(&abandoned).await? else {
        return Ok(());
    };
    for (name, raw) in decode_indices(indices)? {
        let record = &raw["mappings"]["_meta"][UPDATE_RECORD];
        let uuid = index_uuid(&raw)?;
        let aliases = raw["aliases"].as_object();
        if record["fenced"] != true
            || record["dest"] != name
            || record["source"] != promotion.sources[0]
            || !matches!(&promotion.guard, PromotionGuard::BlockingUpdate { source_uuid, .. }
                if record["source_uuid"] == *source_uuid)
            || (!record["destination_uuid"].is_null() && record["destination_uuid"] != uuid)
            || !aliases.is_some_and(|aliases| {
                aliases.len() == 1
                    && aliases
                        .get(&abandoned)
                        .is_some_and(|options| options["is_hidden"] == true)
            })
        {
            return Err(lifecycle_error("abandoned update destination changed before cleanup"));
        }
        // The atomic transfer revoked its write alias. Even a late copy cannot recreate it.
        client.remove_deleted_index(&name).await?;
    }
    Ok(())
}

fn submission_rejected(error: &Error) -> bool {
    matches!(error, Error::InvalidInput(_))
        || matches!(error.status(), Some(401 | 403))
        || (matches!(error, Error::Engine(_)) && matches!(error.status(), Some(400 | 404)) && error.kind().is_some())
}

fn task_result_missing(error: &Error) -> bool {
    (error.status() == Some(404)
        && matches!(
            error.kind(),
            None | Some("resource_not_found_exception" | "task_not_found_exception")
        ))
        || matches!(error, Error::InvalidResponse(_))
        || (error.status().is_some_and(|status| (200..300).contains(&status)) && lost_reply(error))
}

fn lost_reply(error: &Error) -> bool {
    matches!(error, Error::Transport(_) if error.status().is_none())
        || matches!(error, Error::InvalidResponse(_))
        || matches!(error, Error::Engine(engine) if engine.payload["acknowledged"] == false)
        || matches!(error.kind(), Some("invalid_json_response" | "invalid_gzip_response"))
        || matches!(error.status(), Some(408 | 502..=504))
}

fn pending_metadata_restore(index: &Value) -> bool {
    let record = &index["mappings"]["_meta"][UPDATE_RECORD];
    record["ready"] == true
        && record["deferred_blocks"].as_array().is_some_and(|blocks| {
            let settings = normalized_settings(&index["settings"]);
            blocks
                .iter()
                .filter_map(Value::as_str)
                .any(|block| METADATA_BLOCKS.contains(&block) && !settings.get(block).is_some_and(enabled))
        })
}

fn definition_id(definition: &IndexDefinition) -> String {
    let mut definition = json!({"settings": definition.settings(), "mappings": definition.mappings()});
    definition.sort_all_objects();
    marker("definition", &definition.to_string())
}

fn update_alias_name(alias: &str) -> Result<(), Error> {
    literal_name(alias)?;
    if [".sigmie-update-", ".sigmie-rebuild-", ".sigmie-retired-"]
        .iter()
        .any(|prefix| alias.starts_with(prefix))
    {
        return Err(Error::InvalidInput("update uses a reserved lifecycle alias"));
    }
    Ok(())
}

fn index_uuid(index: &Value) -> Result<&str, Error> {
    index["settings"]["index"]["uuid"]
        .as_str()
        .filter(|uuid| !uuid.is_empty())
        .ok_or(Error::InvalidResponse("expected index UUID"))
}

async fn release_update(client: &Client, promotion: &Promotion, unblock: bool) -> Result<(), Error> {
    let source = &promotion.sources[0];
    let owner = promotion.owner().expect("managed update has a source owner");
    let lock = update_lock(source);
    let owners = client.alias_sources(&owner).await?;
    if let PromotionGuard::BlockingUpdate { source_uuid, .. } = &promotion.guard {
        if owners.len() != 1 || !owners.contains_key(source) {
            return Ok(());
        }
        let sources = client
            .verify_sources(&promotion.sources, &promotion.old_alias, Some(&owner))
            .await?;
        if sources[source]["settings"]["index"]["uuid"] != *source_uuid {
            return Err(lifecycle_error("source was replaced before releasing the update"));
        }
        promotion.verify_copy_target(client).await?;
    }
    if owners.len() == 1 && owners.contains_key(source) {
        if unblock {
            // The attempt-specific alias cannot reopen a recreated source or a later owner's source.
            match client
                .put_index_settings(&owner, &json!({"index": {"blocks.write": false}}))
                .await
            {
                Err(error) if error.kind() == Some("index_not_found_exception") => {}
                result => result?,
            }
        }
        let mut actions = vec![
            remove_alias(source, &owner),
            remove_alias(&promotion.destination, &lock),
        ];
        if let Some(alias) = promotion.copy_alias() {
            actions.push(remove_alias(&promotion.destination, &alias));
        }
        match client.update_aliases(&actions).await {
            Err(error)
                if matches!(
                    error.kind(),
                    Some("aliases_not_found_exception" | "index_not_found_exception")
                ) => {}
            result => return result,
        }
    }

    if client.alias_sources(&lock).await?.contains_key(&promotion.destination) {
        match client.delete_alias(&promotion.destination, &lock).await {
            Err(error) if error.status() == Some(404) => {}
            result => result?,
        }
    }
    Ok(())
}

fn verify_complete_source(value: &Value, source: &str) -> Result<(), Error> {
    let includes = &value["includes"];
    let excludes = &value["excludes"];
    let includes_all = includes.is_null()
        || includes == "*"
        || includes
            .as_array()
            .is_some_and(|values| values.is_empty() || values.iter().any(|value| value == "*"));
    let excludes_none = excludes.is_null() || excludes.as_array().is_some_and(Vec::is_empty);
    if value["enabled"] == false || value["enabled"] == "false" || !includes_all || !excludes_none {
        return Err(lifecycle_error(format!(
            "cannot copy every field from '{source}' with disabled or filtered _source"
        )));
    }
    Ok(())
}

fn assert_copied(result: &Value) -> Result<(), Error> {
    if result["failures"] != json!([]) || result["timed_out"] != false || result["updated"].as_u64().unwrap_or(0) > 0 {
        return Err(lifecycle_error(
            "reindex did not complete successfully or source document IDs collided",
        ));
    }
    Ok(())
}
