use serde_json::{Value, json};

use super::{
    Client, Error, IndexDefinition, ManagedIndex,
    definition::{enabled, normalized_settings, unsigned},
    generation::{literal_name, next_generation},
    lifecycle::{
        Promotion, PromotionGuard, RestoreSettings, add_alias, lifecycle_error, recovery_error, remove_alias,
        source_marker, update_lock,
    },
    rebuild::deferred_blocks,
};

struct UpdateCopy {
    promotion: Promotion,
    source_was_write_blocked: bool,
    block_requested: bool,
    batch_size: u64,
}

/// A reindex task with an exclusive claim on the source generation's write block.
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
    /// Retry this method on the same handle if retirement fails after the alias has moved.
    pub async fn update_as(&mut self, alias: &str, definition: &IndexDefinition) -> Result<Self, Error> {
        if let Some(promotion) = &self.pending {
            if alias != promotion.new_alias {
                return Err(lifecycle_error("an earlier update is still finishing on this handle"));
            }
            if !promotion.is_live(&self.client).await? {
                let actions = promotion.swap_actions(&self.client).await?;
                self.client.update_aliases(&actions).await?;
            }
            let updated = promotion.finish_retirement(&self.client).await?;
            *self = updated.clone();
            return Ok(updated);
        }

        let copy = self.prepare_copy(alias, definition).await?;
        let prepared = async {
            let result = self.client.reindex_documents(&copy.body(), true).await?;
            assert_copied(&result)?;
            copy.promotion
                .settings
                .restore_content(&self.client, &copy.promotion.destination)
                .await?;
            copy.promotion.swap_actions(&self.client).await
        }
        .await;

        let actions = match prepared {
            Ok(actions) => actions,
            Err(error) => return Err(copy.rollback(&self.client, error).await),
        };

        // Retain the successful copy before sending the alias request. A lost
        // response must be reconciled before any subsequent update can start.
        self.pending = Some(copy.promotion.clone());
        if let Err(error) = self.client.update_aliases(&actions).await {
            if matches!(error.status(), Some(400 | 404 | 409)) {
                let error = copy.rollback(&self.client, error).await;
                self.pending = None;
                return Err(error);
            }
            return Err(error);
        }

        let updated = copy.promotion.finish_retirement(&self.client).await?;
        *self = updated.clone();
        Ok(updated)
    }

    pub async fn start_update(&self, definition: &IndexDefinition) -> Result<IndexUpdateTask, Error> {
        self.start_update_as(&self.alias, definition).await
    }

    pub async fn start_update_as(&self, alias: &str, definition: &IndexDefinition) -> Result<IndexUpdateTask, Error> {
        if self.pending.is_some() {
            return Err(lifecycle_error("an earlier update is still finishing on this handle"));
        }
        let copy = self.prepare_copy(alias, definition).await?;
        let result = self.client.reindex_documents(&copy.body(), false).await;
        match result {
            Ok(result) => Ok(IndexUpdateTask {
                client: self.client.clone(),
                promotion: copy.promotion,
                source_was_write_blocked: copy.source_was_write_blocked,
                task: result["task"].as_str().expect("reindex validates the task ID").into(),
            }),
            Err(error) => Err(copy.rollback(&self.client, error).await),
        }
    }

    async fn prepare_copy(&self, new_alias: &str, definition: &IndexDefinition) -> Result<UpdateCopy, Error> {
        literal_name(new_alias)?;
        let source = &self.metadata.name;
        let sources = self
            .client
            .verify_sources(std::slice::from_ref(source), &self.alias, None)
            .await?;
        let raw = &sources[source];
        let previous_uuid = &self.metadata.raw["settings"]["index"]["uuid"];
        if !previous_uuid.is_null() && &raw["settings"]["index"]["uuid"] != previous_uuid {
            return Err(lifecycle_error(format!("source index '{source}' was replaced")));
        }
        verify_complete_source(&raw["mappings"]["_source"], source)?;
        let source_settings = normalized_settings(&raw["settings"]);
        let source_was_write_blocked = source_settings.get("blocks.write").is_some_and(enabled);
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

        let destination = next_generation(new_alias);
        let (settings, build_settings) = RestoreSettings::prepare(definition, self.client.is_serverless(), false);
        self.client
            .create_index(&destination, &Value::Object(build_settings), definition.mappings())
            .await?;
        let owner = source_marker(&destination);
        let lock = update_lock(source);
        let mut copy = UpdateCopy {
            promotion: Promotion {
                sources: vec![source.clone()],
                destination,
                old_alias: self.alias.clone(),
                new_alias: new_alias.into(),
                settings,
                guard: PromotionGuard::Update,
            },
            source_was_write_blocked,
            block_requested: false,
            batch_size,
        };

        let claimed = self
            .client
            .update_aliases(&[
                add_alias(source, &owner, json!({"is_hidden": true})),
                add_alias(
                    &copy.promotion.destination,
                    &lock,
                    json!({"is_hidden": true, "is_write_index": true}),
                ),
            ])
            .await;
        if let Err(error) = claimed {
            // A conflict is atomic. Reconcile only an ambiguous claim response.
            if matches!(error.status(), Some(400 | 404 | 409)) {
                return Err(error);
            }
            return Err(copy.rollback(&self.client, error).await);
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
            copy.source_was_write_blocked = source_settings.get("blocks.write").is_some_and(enabled);
            let destination = &copy.promotion.destination;
            let response = self.client.get_index_settings(destination, false).await?;
            let settings = normalized_settings(&response[destination]["settings"]);
            if let Some(pipeline) = settings
                .get("final_pipeline")
                .and_then(Value::as_str)
                .filter(|pipeline| *pipeline != "_none")
            {
                self.client
                    .put_index_settings(destination, &json!({"final_pipeline": "_none"}))
                    .await?;
                copy.promotion.settings.final_pipeline = Some(pipeline.into());
            }
            copy.block_requested = true;
            self.client.block_writes(&owner).await?;
            self.client.refresh(source).await
        }
        .await;
        match prepared {
            Ok(()) => Ok(copy),
            Err(error) => Err(copy.rollback(&self.client, error).await),
        }
    }
}

impl UpdateCopy {
    fn body(&self) -> Value {
        json!({
            "source": {"index": self.promotion.sources[0], "size": self.batch_size},
            "dest": {"index": self.promotion.destination, "version_type": "external", "pipeline": "_none"},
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

impl IndexUpdateTask {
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
        json!({
            "task": self.task,
            "source": self.source(),
            "dest": self.destination(),
            "old_alias": self.promotion.old_alias,
            "new_alias": self.promotion.new_alias,
            "requested_replicas": self.promotion.settings.replicas,
            "requested_refresh": self.promotion.settings.refresh,
            "deferred_blocks": self.promotion.settings.blocks,
            "final_pipeline": self.promotion.settings.final_pipeline,
            "source_was_write_blocked": self.source_was_write_blocked,
            "owns_update_lock": true,
        })
    }

    /// Restore a task previously returned by a Sigmie client, without launching another copy.
    pub fn unpack(client: Client, packed: &Value) -> Result<Self, Error> {
        let get_name = |key| -> Result<String, Error> {
            let name = packed[key]
                .as_str()
                .ok_or(Error::InvalidInput("update task is missing an index or alias name"))?;
            literal_name(name)?;
            Ok(name.into())
        };
        let task = packed["task"]
            .as_str()
            .filter(|task| !task.is_empty())
            .ok_or(Error::InvalidInput("packed update is missing its task ID"))?;
        let source = get_name("source")?;
        let destination = get_name("dest")?;
        if packed["owns_update_lock"] != true || source == destination {
            return Err(Error::InvalidInput(
                "packed update requires distinct indices and an owned update lock",
            ));
        }
        let replicas = match &packed["requested_replicas"] {
            Value::Null => None,
            value => Some(unsigned(value).ok_or(Error::InvalidInput("invalid update replica count"))?),
        };
        let refresh = packed["requested_refresh"]
            .as_str()
            .unwrap_or(if client.is_serverless() { "5s" } else { "1s" })
            .into();
        let final_pipeline = packed["final_pipeline"].as_str().map(str::to_owned);
        let blocks = deferred_blocks(packed.get("deferred_blocks"))?;
        Ok(Self {
            client,
            promotion: Promotion {
                sources: vec![source],
                destination,
                old_alias: get_name("old_alias")?,
                new_alias: get_name("new_alias")?,
                settings: RestoreSettings {
                    replicas,
                    refresh,
                    blocks,
                    final_pipeline,
                },
                guard: PromotionGuard::Update,
            },
            source_was_write_blocked: packed["source_was_write_blocked"] == true,
            task: task.into(),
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
        let result = self.client.task_status(&self.task, wait).await;
        let result = match result {
            Ok(status) => status,
            Err(error) if matches!(&error, Error::Engine(engine) if engine.payload["completed"] == true) => {
                return Err(self.rollback(error).await);
            }
            Err(error) if wait && (error.kind() == Some("timeout_exception") || error.status() == Some(408)) => {
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        if result["completed"] == false {
            return Ok(false);
        }
        if let Err(error) = assert_copied(&result["response"]) {
            return Err(self.rollback(error).await);
        }
        Ok(true)
    }

    async fn promote(&self) -> Result<ManagedIndex, Error> {
        if !self.promotion.is_live(&self.client).await? {
            self.promotion
                .settings
                .restore_content(&self.client, self.destination())
                .await?;
            let actions = match self.promotion.swap_actions(&self.client).await {
                Ok(actions) => actions,
                Err(error) => {
                    let owner = source_marker(self.destination());
                    if self.client.alias_sources(&owner).await?.is_empty() {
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
        match release_update(&self.client, &self.promotion, !self.source_was_write_blocked).await {
            Ok(()) => cause,
            Err(recovery) => recovery_error(cause, recovery),
        }
    }
}

async fn release_update(client: &Client, promotion: &Promotion, unblock: bool) -> Result<(), Error> {
    let source = &promotion.sources[0];
    let owner = source_marker(&promotion.destination);
    let lock = update_lock(source);
    if client.alias_sources(&owner).await?.contains_key(source) {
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
        match client
            .update_aliases(&[
                remove_alias(source, &owner),
                remove_alias(&promotion.destination, &lock),
            ])
            .await
        {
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
