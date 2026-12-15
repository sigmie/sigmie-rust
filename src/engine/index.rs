use std::collections::{BTreeMap, BTreeSet};

use reqwest::Method;
use serde_json::{Value, json};

use super::Refresh;
use super::response::{Error, engine_error, failed_shards, incomplete_shards, object, positive};
use super::transport::{Body, Client, Engine, Response, require_target, segment, target};

pub(super) const MISSING_REINDEX_TASK: &str = "reindex response has no task ID";

#[derive(Clone, Debug, PartialEq)]
pub enum AliasAction {
    Add {
        index: String,
        alias: String,
        options: Value,
    },
    Remove {
        index: String,
        alias: String,
        must_exist: Option<bool>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListedIndex {
    pub name: String,
    pub health: String,
    pub status: String,
    pub uuid: String,
    pub primary_shards: u64,
    pub replica_shards: u64,
    pub documents_count: u64,
    pub documents_deleted: u64,
    pub store_size: String,
    pub primary_store_size: String,
    pub dataset_size: String,
    pub aliases: Vec<String>,
}

impl ListedIndex {
    pub fn from_raw(row: &Value, aliases: Vec<String>) -> Result<Self, Error> {
        object(row)?;
        let text = |key| row[key].as_str().unwrap_or_default().to_owned();
        let count = |key| super::definition::unsigned(&row[key]).unwrap_or(0);
        let name = row["index"]
            .as_str()
            .ok_or(Error::InvalidResponse("expected a CAT index name"))?;
        let primary_store_size = text("pri.store.size");
        let dataset_size = row["dataset.size"].as_str().unwrap_or(&primary_store_size).to_owned();
        Ok(Self {
            name: name.into(),
            health: text("health"),
            status: text("status"),
            uuid: text("uuid"),
            primary_shards: count("pri"),
            replica_shards: count("rep"),
            documents_count: count("docs.count"),
            documents_deleted: count("docs.deleted"),
            store_size: text("store.size"),
            primary_store_size,
            dataset_size,
            aliases,
        })
    }
}

impl AliasAction {
    fn raw(&self) -> Result<Value, Error> {
        match self {
            Self::Add { index, alias, options } => {
                require_target(index)?;
                require_target(alias)?;
                let mut options = object(options)?.clone();
                options.insert("index".into(), json!(index));
                options.insert("alias".into(), json!(alias));
                Ok(json!({ "add": options }))
            }
            Self::Remove {
                index,
                alias,
                must_exist,
            } => {
                require_target(index)?;
                require_target(alias)?;
                let mut remove = json!({ "index": index, "alias": alias });
                if let Some(must_exist) = must_exist {
                    remove["must_exist"] = json!(must_exist);
                }
                Ok(json!({ "remove": remove }))
            }
        }
    }
}

impl Client {
    pub async fn create_index(&self, index: &str, settings: &Value, mappings: &Value) -> Result<Value, Error> {
        object(settings)?;
        object(mappings)?;
        self.put_index(index, &json!({ "settings": settings, "mappings": mappings }))
            .await
    }

    /// Create an index from its full JSON body, including optional aliases.
    pub async fn put_index(&self, index: &str, body: &Value) -> Result<Value, Error> {
        object(body)?;
        let path = format!("/{}", segment(index, false)?);
        let response = self.send(Method::PUT, &path, &[], Body::Json(body)).await?;
        if response.json["shards_acknowledged"] == false {
            return Err(response.into_error());
        }
        acknowledged(response)
    }

    pub async fn index_exists(&self, index: &str) -> Result<bool, Error> {
        require_target(index)?;
        self.exists(&target(index, "")?).await
    }

    pub async fn get_index(&self, index: &str) -> Result<Option<Value>, Error> {
        self.get_index_with_params(index, &[]).await
    }

    pub async fn get_index_with_params(&self, index: &str, params: &[(&str, &str)]) -> Result<Option<Value>, Error> {
        require_target(index)?;
        index_lookup(self.send(Method::GET, &target(index, "")?, params, Body::Empty).await)
    }

    pub async fn delete_index(&self, index: &str) -> Result<(), Error> {
        let path = format!("/{}", segment(index, false)?);
        let response = self.send(Method::DELETE, &path, &[], Body::Empty).await?;
        acknowledged(response).map(drop)
    }

    /// Resolve literal index names and aliases, then delete each physical index once.
    pub async fn delete_indices(&self, targets: &[&str]) -> Result<(), Error> {
        let mut physical = BTreeSet::new();
        for &target in targets {
            super::literal_name(target)?;
            if let Some(raw) = self.get_index(target).await? {
                for (name, metadata) in super::lifecycle::decode_indices(raw)? {
                    super::literal_name(&name)?;
                    if name != target && !metadata["aliases"][target].is_object() {
                        return Err(Error::InvalidResponse(
                            "index does not match the requested name or alias",
                        ));
                    }
                    physical.insert(name);
                }
            }
        }
        for name in physical {
            self.remove_deleted_index(&name).await?;
        }
        Ok(())
    }

    pub async fn refresh(&self, index: &str) -> Result<(), Error> {
        require_target(index)?;
        let response = self
            .send(Method::POST, &target(index, "_refresh")?, &[], Body::Empty)
            .await?;
        if failed_shards(&response.json) {
            return Err(response.into_error());
        }
        Ok(())
    }

    pub async fn list_indices(&self, pattern: &str) -> Result<Vec<Value>, Error> {
        let path = if pattern.is_empty() {
            "/_cat/indices".to_owned()
        } else {
            format!("/_cat/indices/{}", segment(pattern, true)?)
        };
        const BASE_COLUMNS: &str =
            "index,health,status,uuid,pri,rep,docs.count,docs.deleted,store.size,pri.store.size,creation.date.string";
        const ES_COLUMNS: &str = "index,health,status,uuid,pri,rep,docs.count,docs.deleted,store.size,pri.store.size,creation.date.string,dataset.size";
        let columns = match self.engine() {
            Engine::Elasticsearch => ES_COLUMNS,
            Engine::OpenSearch => BASE_COLUMNS,
        };
        let response = match self
            .send(Method::GET, &path, &[("format", "json"), ("h", columns)], Body::Empty)
            .await
        {
            Err(error)
                if self.engine() == Engine::Elasticsearch
                    && error.status() == Some(400)
                    && error.kind() == Some("illegal_argument_exception")
                    && error.reason().is_some_and(|reason| reason.contains("dataset.size")) =>
            {
                self.send(
                    Method::GET,
                    &path,
                    &[("format", "json"), ("h", BASE_COLUMNS)],
                    Body::Empty,
                )
                .await?
            }
            result => result?,
        };
        let Value::Array(indices) = response.json else {
            return Err(Error::InvalidResponse("expected a list of indices"));
        };
        Ok(indices)
    }

    /// List matching indices with their aliases and CAT storage metrics.
    pub async fn listed_indices(&self, pattern: &str) -> Result<Vec<ListedIndex>, Error> {
        let rows = self.list_indices(pattern).await?;
        if rows.is_empty() {
            return Ok(vec![]);
        }
        let response = self
            .send(
                Method::GET,
                "/_cat/aliases",
                &[("format", "json"), ("h", "index,alias")],
                Body::Empty,
            )
            .await?;
        let aliases = response
            .json
            .as_array()
            .ok_or(Error::InvalidResponse("expected a list of aliases"))?;
        let mut by_index = BTreeMap::<&str, Vec<String>>::new();
        for alias in aliases {
            if let (Some(index), Some(name)) = (alias["index"].as_str(), alias["alias"].as_str()) {
                by_index.entry(index).or_default().push(name.into());
            }
        }
        rows.iter()
            .map(|row| {
                let aliases = row["index"]
                    .as_str()
                    .and_then(|name| by_index.remove(name))
                    .unwrap_or_default();
                ListedIndex::from_raw(row, aliases)
            })
            .collect()
    }

    pub async fn put_index_settings(&self, index: &str, settings: &Value) -> Result<(), Error> {
        require_target(index)?;
        object(settings)?;
        let response = self
            .send(Method::PUT, &target(index, "_settings")?, &[], Body::Json(settings))
            .await?;
        acknowledged(response).map(drop)
    }

    pub async fn get_index_settings(&self, index: &str, flat: bool) -> Result<Value, Error> {
        require_target(index)?;
        let flat = if flat { "true" } else { "false" };
        Ok(self
            .send(
                Method::GET,
                &target(index, "_settings")?,
                &[("flat_settings", flat)],
                Body::Empty,
            )
            .await?
            .json)
    }

    pub async fn put_index_mapping(&self, index: &str, mapping: &Value) -> Result<(), Error> {
        require_target(index)?;
        object(mapping)?;
        let response = self
            .send(Method::PUT, &target(index, "_mapping")?, &[], Body::Json(mapping))
            .await?;
        acknowledged(response).map(drop)
    }

    pub async fn stats(&self, index: &str) -> Result<Value, Error> {
        let response = self
            .send(Method::GET, &target(index, "_stats")?, &[], Body::Empty)
            .await?;
        if failed_shards(&response.json) {
            return Err(response.into_error());
        }
        Ok(response.json)
    }

    pub async fn force_merge(&self, index: &str, max_segments: u32) -> Result<(), Error> {
        require_target(index)?;
        if max_segments == 0 {
            return Err(Error::InvalidInput("max segments must be positive"));
        }
        let max_segments = max_segments.to_string();
        let response = self
            .send(
                Method::POST,
                &target(index, "_forcemerge")?,
                &[("max_num_segments", &max_segments)],
                Body::Empty,
            )
            .await?;
        if failed_shards(&response.json) {
            return Err(response.into_error());
        }
        Ok(())
    }

    pub async fn create_alias(&self, index: &str, alias: &str) -> Result<(), Error> {
        let path = format!("/{}/_alias/{}", segment(index, true)?, segment(alias, false)?);
        let response = self.send(Method::PUT, &path, &[], Body::Empty).await?;
        acknowledged(response).map(drop)
    }

    pub async fn delete_alias(&self, index: &str, alias: &str) -> Result<(), Error> {
        let path = format!("/{}/_alias/{}", segment(index, true)?, segment(alias, false)?);
        let response = self.send(Method::DELETE, &path, &[], Body::Empty).await?;
        acknowledged(response).map(drop)
    }

    pub async fn alias_exists(&self, alias: &str) -> Result<bool, Error> {
        self.exists(&format!("/_alias/{}", segment(alias, true)?)).await
    }

    pub async fn get_alias(&self, alias: &str) -> Result<Option<Value>, Error> {
        let path = format!("/_alias/{}", segment(alias, true)?);
        let response = self.exchange(Method::GET, &path, &[], Body::Empty).await?;
        if response.status == 404 {
            return Ok(None);
        }
        index_lookup(response.check().map(|()| response))
    }

    /// Apply multiple alias actions in one engine request.
    pub async fn update_aliases(&self, actions: &[AliasAction]) -> Result<(), Error> {
        if actions.is_empty() {
            return Ok(());
        }
        let actions = actions.iter().map(AliasAction::raw).collect::<Result<Vec<_>, _>>()?;
        let response = self
            .send(
                Method::POST,
                "/_aliases",
                &[],
                Body::Json(&json!({ "actions": actions })),
            )
            .await?;
        if response.json["errors"] == true {
            let failure = response.json["action_results"].as_array().and_then(|results| {
                results
                    .iter()
                    .find(|item| !item["error"].is_null() || item["status"].as_u64().unwrap_or(200) >= 400)
            });
            let status = failure
                .and_then(|item| item["status"].as_u64())
                .and_then(|status| u16::try_from(status).ok())
                .unwrap_or(response.status);
            let mut payload = response.json.clone();
            payload["error"] = failure
                .map(|item| item["error"].clone())
                .filter(|error| !error.is_null())
                .unwrap_or_else(|| json!({ "type": "alias_action_failed" }));
            return Err(response.diagnostics(engine_error(status, payload)));
        }
        acknowledged(response).map(drop)
    }

    pub async fn put_index_template(&self, name: &str, body: &Value) -> Result<(), Error> {
        object(body)?;
        let path = format!("/_index_template/{}", segment(name, false)?);
        let response = self.send(Method::PUT, &path, &[], Body::Json(body)).await?;
        acknowledged(response).map(drop)
    }

    pub async fn get_index_template(&self, name: &str) -> Result<Option<Value>, Error> {
        let path = format!("/_index_template/{}", segment(name, false)?);
        let response = self.exchange(Method::GET, &path, &[], Body::Empty).await?;
        if response.status == 404 {
            return Ok(None);
        }
        response.check()?;
        Ok(Some(response.json))
    }

    pub async fn count(&self, index: &str, query: Option<&Value>) -> Result<u64, Error> {
        let body = query.map(object).transpose()?.map(|query| json!({ "query": query }));
        let method = if body.is_some() { Method::POST } else { Method::GET };
        let response = self
            .send(
                method,
                &target(index, "_count")?,
                &[("format", "json")],
                body.as_ref().map_or(Body::Empty, Body::Json),
            )
            .await?;
        if incomplete_shards(&response.json) {
            return Err(response.into_error());
        }
        response.json["count"]
            .as_u64()
            .ok_or(Error::InvalidResponse("expected an engine document count"))
    }

    pub async fn delete_by_query(&self, index: &str, query: &Value, refresh: Refresh) -> Result<Value, Error> {
        require_target(index)?;
        object(query)?;
        let refresh = if refresh == Refresh::None { "false" } else { "true" };
        let response = self
            .send(
                Method::POST,
                &target(index, "_delete_by_query")?,
                &[("refresh", refresh)],
                Body::Json(&json!({ "query": query })),
            )
            .await?;
        assert_completed(response)
    }

    pub async fn update_by_query(&self, index: &str, body: &Value, refresh: Refresh) -> Result<Value, Error> {
        require_target(index)?;
        object(body)?;
        let refresh = if refresh == Refresh::None { "false" } else { "true" };
        let response = self
            .send(
                Method::POST,
                &target(index, "_update_by_query")?,
                &[("refresh", refresh)],
                Body::Json(body),
            )
            .await?;
        assert_completed(response)
    }

    pub async fn rollover(&self, alias: &str, body: &Value) -> Result<Value, Error> {
        require_target(alias)?;
        object(body)?;
        let response = self
            .send(Method::POST, &target(alias, "_rollover")?, &[], Body::Json(body))
            .await?;
        if response.json["rolled_over"] == false && !failed_shards(&response.json) {
            return Ok(response.json);
        }
        acknowledged(response)
    }

    pub async fn tasks(&self) -> Result<Value, Error> {
        assert_completed(self.send(Method::GET, "/_tasks", &[], Body::Empty).await?)
    }

    pub async fn reindex(&self, body: &Value, wait_for_completion: bool) -> Result<Value, Error> {
        self.send_reindex(body, wait_for_completion, false, false).await
    }

    /// Copy documents with their external versions and refresh the destination.
    /// Pass a pipeline ID to transform the copies or "_none" to bypass the default pipeline.
    pub async fn copy_documents(
        &self,
        source: &str,
        destination: &str,
        wait_for_completion: bool,
        pipeline: Option<&str>,
        batch_size: u64,
    ) -> Result<Value, Error> {
        self.copy_to(source, destination, wait_for_completion, pipeline, batch_size, false)
            .await
    }

    pub(super) async fn copy_to(
        &self,
        source: &str,
        destination: &str,
        wait_for_completion: bool,
        pipeline: Option<&str>,
        batch_size: u64,
        require_alias: bool,
    ) -> Result<Value, Error> {
        require_target(source)?;
        require_target(destination)?;
        if batch_size == 0 {
            return Err(Error::InvalidInput("copy batch size must be positive"));
        }
        let mut destination = json!({"index": destination, "version_type": "external"});
        if let Some(pipeline) = pipeline {
            destination["pipeline"] = json!(pipeline);
        }
        let body = json!({"source": {"index": source, "size": batch_size}, "dest": destination});
        self.send_reindex(&body, wait_for_completion, true, require_alias).await
    }

    async fn send_reindex(
        &self,
        body: &Value,
        wait_for_completion: bool,
        refresh: bool,
        require_alias: bool,
    ) -> Result<Value, Error> {
        object(body)?;
        let wait = if wait_for_completion { "true" } else { "false" };
        let mut query = vec![("wait_for_completion", wait)];
        if refresh {
            query.push(("refresh", "true"));
        }
        if require_alias {
            query.push(("require_alias", "true"));
        }
        let response = self.send(Method::POST, "/_reindex", &query, Body::Json(body)).await?;
        if !wait_for_completion && response.json["task"].as_str().is_none_or(str::is_empty) {
            return Err(Error::InvalidResponse(MISSING_REINDEX_TASK));
        }
        assert_completed(response)
    }

    pub async fn task(&self, id: &str) -> Result<Value, Error> {
        self.task_status(id, false).await
    }

    pub(super) async fn task_status(&self, id: &str, wait: bool) -> Result<Value, Error> {
        let path = format!("/_tasks/{}", segment(id, false)?);
        let params = [("wait_for_completion", "true"), ("timeout", "1s")];
        let response = self
            .send(Method::GET, &path, if wait { &params } else { &[] }, Body::Empty)
            .await?;
        if response.json["completed"].as_bool().is_none() {
            return Err(Error::InvalidResponse("task response has no boolean completion flag"));
        }
        assert_completed(response)
    }
}

pub(super) fn acknowledged(response: Response) -> Result<Value, Error> {
    if response.json["acknowledged"] != true || failed_shards(&response.json) {
        return Err(response.into_error());
    }
    Ok(response.json)
}

fn index_lookup(response: Result<Response, Error>) -> Result<Option<Value>, Error> {
    let response = match response {
        Err(error) if error.kind() == Some("index_not_found_exception") => return Ok(None),
        response => response?,
    };
    let indices = response
        .json
        .as_object()
        .ok_or(Error::InvalidResponse("expected index metadata"))?;
    Ok((!indices.is_empty()).then_some(response.json))
}

fn assert_completed(mut response: Response) -> Result<Value, Error> {
    let payload = &response.json;
    let result = payload.get("response").unwrap_or(payload);
    let has_failures = |key| payload[key].as_array().is_some_and(|failures| !failures.is_empty());
    let partial = failed_shards(payload) || has_failures("node_failures") || has_failures("task_failures");
    let incomplete = payload["completed"] != false
        && (result["failures"]
            .as_array()
            .is_some_and(|failures| !failures.is_empty())
            || positive(&result["version_conflicts"])
            || result["timed_out"] == true
            || result["cancelled"] == true
            || result["canceled"].as_bool().unwrap_or(!result["canceled"].is_null())
            || payload["task"]["cancelled"] == true
            || !result["error"].is_null());
    if partial || incomplete {
        let status = result
            .pointer("/failures/0/status")
            .and_then(Value::as_u64)
            .and_then(|status| u16::try_from(status).ok())
            .unwrap_or(response.status);
        response.status = status;
        return Err(response.into_error());
    }
    Ok(response.json)
}
