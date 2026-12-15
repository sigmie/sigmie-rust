use reqwest::Method;
use serde_json::{Value, json};

use super::{
    IndexUpdateTask, PreviousCopy, TaskProgress, lost_reply, matches_reindex, pack_copy, recovery_record,
    release_update, update_alias_name, update_meta, verify_complete_source,
};
use crate::engine::{
    Client, Error, ManagedIndex,
    definition::{UPDATE_RECORD, unsigned, write_blocked},
    generation::{literal_name, marker},
    index::acknowledged,
    lifecycle::{
        Promotion, PromotionGuard, RestoreSettings, add_alias, lifecycle_error, recovery_error, remove_alias,
        source_marker, update_lock,
    },
    rebuild::deferred_blocks,
    transport::{Body, target},
};

impl IndexUpdateTask {
    pub(super) fn previous(&self) -> PreviousCopy {
        PreviousCopy {
            promotion: self.promotion.clone(),
            source_was_write_blocked: self.source_was_write_blocked,
            task: Some(self.task.clone()),
        }
    }

    pub(super) async fn record_with_retry(&self, definition_id: &str, ready: bool) -> Result<(), Error> {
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
        acknowledged(response)?;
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

    pub(super) fn unpack_promotion(client: &Client, packed: &Value, task: &str) -> Result<Promotion, Error> {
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

    pub(super) async fn observe(&self, wait: bool) -> Result<TaskProgress, Error> {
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
        let alias = self.promotion.copy_alias();
        let destination = alias.as_deref().unwrap_or_else(|| self.destination());
        matches_reindex(status, self.source(), destination)
    }

    pub(super) async fn promote(&self) -> Result<ManagedIndex, Error> {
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

    pub(super) async fn rollback(&self, cause: Error) -> Error {
        let result = match &self.promotion.guard {
            PromotionGuard::Update | PromotionGuard::BlockingUpdate { .. } => {
                release_update(
                    &self.client,
                    &self.promotion,
                    !self.source_was_write_blocked,
                    Some(&self.task),
                )
                .await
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
            let verified = async {
                let sources = self
                    .client
                    .verify_sources(&self.promotion.sources, &self.promotion.old_alias, Some(owner))
                    .await?;
                if !write_blocked(&sources[self.source()]) {
                    return Err(lifecycle_error(
                        "source writes reopened before the external update could claim its lock",
                    ));
                }
                Ok(())
            }
            .await;
            if let Err(cause) = verified {
                let cleanup = self
                    .client
                    .update_aliases(&[
                        remove_alias(self.source(), owner),
                        remove_alias(self.destination(), &lock),
                    ])
                    .await;
                return match cleanup {
                    Ok(()) => Err(cause),
                    Err(recovery) => Err(recovery_error(cause, recovery)),
                };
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

fn assert_copied(result: &Value) -> Result<(), Error> {
    if result["failures"] != json!([]) || result["timed_out"] != false || result["updated"].as_u64().unwrap_or(0) > 0 {
        return Err(lifecycle_error(
            "reindex did not complete successfully or source document IDs collided",
        ));
    }
    Ok(())
}
