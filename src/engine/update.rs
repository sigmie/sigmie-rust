mod cleanup;
mod task;

use cleanup::{cancel_stale_task, clean_abandoned, release_update};
use serde_json::{Value, json};

use super::{
    Client, Error, IndexDefinition, IndexMetadata, ManagedIndex,
    definition::{METADATA_BLOCKS, UPDATE_RECORD, enabled, normalized_settings, unsigned, write_blocked},
    generation::{generation_prefix, literal_name, marker, next_generation},
    index::MISSING_REINDEX_TASK,
    lifecycle::{
        BLOCKING_SOURCE_PREFIX, Promotion, PromotionGuard, RestoreSettings, UpdateFence, add_alias, lifecycle_error,
        recovery_error, remove_alias, retired_marker, update_finish, update_lock,
    },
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
    task: Option<String>,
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

#[derive(PartialEq, Eq)]
enum SubmissionFailure {
    Rejected,
    AcknowledgementLost,
    Unconfirmed,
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
                            if let Err(error) = task.record_with_retry(&definition_id, false).await {
                                return Err(task.rollback(error).await);
                            }
                            task
                        }
                        Err(error) => match submission_failure(&error) {
                            SubmissionFailure::Rejected => return Err(copy.rollback(&self.client, error).await),
                            SubmissionFailure::AcknowledgementLost if !recovered_loss => {
                                recovered_loss = true;
                                next = RecoveredCopy::Prepare(Some(copy.previous()));
                                continue;
                            }
                            _ => return Err(error),
                        },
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
            Err(error) if submission_failure(&error) == SubmissionFailure::Rejected => {
                Err(copy.rollback(&self.client, error).await)
            }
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
                                    fence: UpdateFence::Physical,
                                },
                            },
                            // Earlier clients recorded this after submission. Preserve an unknown original block.
                            source_was_write_blocked: write_blocked(&source.raw),
                            task: None,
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
        if raw["aliases"].get(update_finish(&destination.metadata.name)).is_none()
            && !pending_metadata_restore(&self.client, &destination.metadata.name, raw).await?
        {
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
        if pending_metadata_restore(&self.client, source, raw).await? {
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
                fence: UpdateFence::AliasOnly,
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
        let reservation = reservation_marker(destination);
        self.client
            .put_index(
                destination,
                &json!({
                    "settings": build_settings,
                    "mappings": mappings,
                    "aliases": {reservation.as_str(): {"is_hidden": true}},
                }),
            )
            .await?;
        let build_state = if let PromotionGuard::BlockingUpdate { destination_uuid, .. } = &mut copy.promotion.guard {
            let response = match self.client.get_index_settings(destination, false).await {
                Ok(response) => response,
                Err(cause) => {
                    return Err(match self.client.remove_marked_index(destination, &reservation).await {
                        Ok(()) => cause,
                        Err(recovery) => recovery_error(cause, recovery),
                    });
                }
            };
            *destination_uuid = match index_uuid(&response[destination]) {
                Ok(uuid) => uuid.into(),
                Err(cause) => {
                    return Err(match self.client.remove_marked_index(destination, &reservation).await {
                        Ok(()) => cause,
                        Err(recovery) => recovery_error(cause, recovery),
                    });
                }
            };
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
                let old = &previous.promotion.destination;
                if matches!(
                    previous.promotion.guard,
                    PromotionGuard::BlockingUpdate {
                        fence: UpdateFence::AliasOnly,
                        ..
                    }
                ) {
                    actions.push(remove_alias(old, &alias));
                    actions.push(add_alias(
                        old,
                        &abandoned_marker(&copy.promotion),
                        json!({"is_hidden": true}),
                    ));
                } else {
                    // Dropping a legacy lowercase alias would let a later batch auto-create it.
                    actions.push(add_alias(
                        old,
                        &alias,
                        json!({"is_hidden": true, "is_write_index": false}),
                    ));
                }
            }
        }
        actions.push(add_alias(source, &owner, json!({"is_hidden": true})));
        actions.push(add_write_alias(destination, &lock));
        if let Some(alias) = copy.promotion.copy_alias() {
            actions.push(add_write_alias(destination, &alias));
        }
        actions.push(remove_alias(destination, &reservation));
        let claim = self.client.update_aliases(&actions).await;
        if let Err(error) = claim {
            if definition_id.is_none() && matches!(error.status(), Some(400 | 404 | 409)) {
                return Err(match self.client.remove_marked_index(destination, &reservation).await {
                    Ok(()) => error,
                    Err(recovery) => recovery_error(error, recovery),
                });
            }
            if previous.is_none() || copy.promotion.verify_copy_target(&self.client).await.is_err() {
                return Err(copy.rollback(&self.client, error).await);
            }
        }
        if definition_id.is_some() {
            let known_task =
                previous.and_then(|copy| Some((copy.promotion.destination.as_str(), copy.task.as_deref()?)));
            clean_abandoned(&self.client, &copy.promotion, known_task).await?;
        }
        if let Some(previous) = previous
            && let Some(task) = &previous.task
            && let PromotionGuard::BlockingUpdate {
                fence,
                destination_uuid,
                ..
            } = &previous.promotion.guard
            && *fence != UpdateFence::AliasOnly
        {
            // Legacy targets stay in place after losing the source's update lock.
            let destination = &previous.promotion.destination;
            let alias = fence.copy_alias(destination, destination_uuid);
            cancel_stale_task(&self.client, task, source, alias.as_deref().unwrap_or(destination)).await;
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
            task: None,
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
        match release_update(client, &self.promotion, unblock, None).await {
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
        let fence = update_fence(record)?;
        let fenced = fence != UpdateFence::Physical;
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
            fence,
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
            task: self.task.clone(),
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
        fence,
    } = &promotion.guard
    else {
        unreachable!("only blocking updates write a recovery record");
    };
    let mut record = pack_copy(promotion, source_was_write_blocked);
    record["definition"] = json!(definition_id);
    record["source_uuid"] = json!(source_uuid);
    record["fenced"] = match fence {
        UpdateFence::Physical => json!(false),
        UpdateFence::LegacyAlias => json!(true),
        UpdateFence::AliasOnly => json!("alias_only"),
    };
    record["ready"] = json!(ready);
    if let Some(task) = task {
        record["task"] = json!(task);
        record["destination_uuid"] = json!(destination_uuid);
    }
    record
}

fn update_fence(record: &Value) -> Result<UpdateFence, Error> {
    match &record["fenced"] {
        Value::Null | Value::Bool(false) => Ok(UpdateFence::Physical),
        Value::Bool(true) => Ok(UpdateFence::LegacyAlias),
        Value::String(fence) if fence == "alias_only" => Ok(UpdateFence::AliasOnly),
        _ => Err(Error::InvalidResponse("invalid update destination fence")),
    }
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

fn reservation_marker(destination: &str) -> String {
    marker(".sigmie-update-unclaimed", destination)
}

fn matches_reindex(status: &Value, source: &str, destination: &str) -> bool {
    let task = &status["task"];
    let expected = format!("reindex from [{source}] to [{destination}]");
    task["action"] == "indices:data/write/reindex"
        && task["description"].as_str().is_some_and(|description| {
            // Elasticsearch 7 appends its default document type to the destination.
            description == expected || description.strip_suffix("[_doc]") == Some(expected.as_str())
        })
}

fn submission_failure(error: &Error) -> SubmissionFailure {
    use SubmissionFailure::*;

    match error {
        Error::InvalidResponse(MISSING_REINDEX_TASK) => return AcknowledgementLost,
        Error::InvalidInput(_) | Error::InvalidResponse(_) | Error::NoLiveNodes => return Rejected,
        Error::Transport(error) if error.is_builder() || error.is_connect() => return Rejected,
        Error::Transport(error) if error.status().is_none() => return AcknowledgementLost,
        _ => {}
    }

    let status = error.status();
    let malformed = matches!(error.kind(), Some("invalid_json_response" | "invalid_gzip_response"));
    let structured = match error {
        Error::Engine(_) => error.kind().is_some() && !malformed,
        Error::Transport(error) => error
            .response_body
            .as_deref()
            .and_then(|body| serde_json::from_str::<Value>(body).ok())
            .is_some_and(|body| body["error"]["type"].is_string()),
        _ => false,
    };
    if structured || matches!(status, Some(401 | 403 | 405 | 409 | 413 | 415 | 422 | 429)) {
        Rejected
    } else if matches!(status, Some(408 | 502 | 504)) || (malformed && matches!(status, Some(200..=299))) {
        AcknowledgementLost
    } else {
        Unconfirmed
    }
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

async fn pending_metadata_restore(client: &Client, name: &str, index: &Value) -> Result<bool, Error> {
    let record = &index["mappings"]["_meta"][UPDATE_RECORD];
    if record["ready"] != true
        || record["dest"] != name
        || !record["deferred_blocks"].as_array().is_some_and(|blocks| {
            blocks
                .iter()
                .filter_map(Value::as_str)
                .any(|block| METADATA_BLOCKS.contains(&block))
        })
    {
        return Ok(false);
    }
    let source = record["source"]
        .as_str()
        .ok_or(Error::InvalidResponse("expected retired source index"))?;
    literal_name(source)?;
    let uuid = record["source_uuid"]
        .as_str()
        .ok_or(Error::InvalidResponse("expected update source UUID"))?;
    client.owns_index(source, &retired_marker(name), Some(uuid)).await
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
