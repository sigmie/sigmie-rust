use std::collections::HashMap;

use reqwest::Method;
use serde_json::{Value, json};

use super::Collection;
use crate::engine::{
    BulkOperation, Error, Revision,
    response::{engine_error, object},
    transport::{Body, target},
};
use crate::search::Properties;

pub(super) enum Snapshot {
    Missing,
    Found {
        source: Value,
        index: String,
        revision: Revision,
    },
}

impl Snapshot {
    pub(super) fn write(&self, id: String, source: Value) -> Result<BulkOperation, Error> {
        object(&source)?;
        Ok(match self {
            Self::Missing => BulkOperation::Create { id: Some(id), source },
            Self::Found {
                source: before,
                index,
                revision,
            } => {
                let mut changes = Vec::new();
                source_changes(before, &source, &mut Vec::new(), &mut changes);
                BulkOperation::Update {
                    id,
                    revision: Some(revision.clone()),
                    body: json!({"script":{"source": APPLY_CHANGES, "params":{"index":index,"changes":changes}}}),
                }
            }
        })
    }
}

const APPLY_CHANGES: &str = r#"
if (ctx._index != params.index) {
    throw new IllegalStateException('Write index changed during patch');
}
if (params.changes.isEmpty()) { ctx.op = 'noop'; }
for (def change : params.changes) {
    def target = ctx._source;
    def path = change.path;
    for (int i = 0; i < path.size() - 1; ++i) { target = target.get(path[i]); }
    def key = path[path.size() - 1];
    if (change.containsKey('value')) { target.put(key, change.value); }
    else { target.remove(key); }
}"#;

fn source_changes<'a>(before: &'a Value, after: &'a Value, path: &mut Vec<&'a str>, changes: &mut Vec<Value>) {
    if before == after {
        return;
    }
    if let (Some(old), Some(new)) = (before.as_object(), after.as_object()) {
        for (key, value) in new {
            path.push(key);
            match old.get(key) {
                Some(previous) => source_changes(previous, value, path, changes),
                None => changes.push(json!({"path":path,"value":value})),
            }
            path.pop();
        }
        for key in old.keys().filter(|key| !new.contains_key(*key)) {
            path.push(key);
            changes.push(json!({"path":path}));
            path.pop();
        }
    } else {
        changes.push(json!({"path":path,"value":after}));
    }
}

pub(super) fn merge_source(current: &mut Value, patch: &Value, properties: Option<&Properties>) {
    let (Some(old), Some(new)) = (current.as_object_mut(), patch.as_object()) else {
        *current = patch.clone();
        return;
    };
    for (key, value) in new {
        let field = properties.and_then(|props| {
            props
                .0
                .iter()
                .find(|f| f.name == *key)
                .or_else(|| props.resolve(key).map(|(f, _)| f))
        });
        let atomic = field.is_some_and(|field| field.ty().ends_with("_range") || field.ty() == "geo_point");
        if !atomic && let Some(previous) = old.get_mut(key) {
            merge_source(previous, value, field.map(|f| &f.children));
        } else {
            old.insert(key.clone(), value.clone());
        }
    }
}

impl Collection {
    pub(super) async fn snapshots(&self, ids: &[&str]) -> Result<HashMap<String, Snapshot>, Error> {
        let mut snapshots = HashMap::new();
        if ids.is_empty() {
            return Ok(snapshots);
        }
        let body = json!({"ids":ids});
        let initial_routing: Vec<_> = self
            .routing
            .as_deref()
            .map(|value| ("routing", value))
            .into_iter()
            .collect();
        let mut response = self
            .client
            .send(
                Method::POST,
                &target(&self.index, "_mget")?,
                &initial_routing,
                Body::Json(&body),
            )
            .await?;
        let first = &response.json["docs"][0]["error"];
        let needs_alias_lookup = first["type"] == "illegal_argument_exception"
            && first["reason"].as_str().is_some_and(|reason| {
                reason.contains("has more than one index associated with it") || reason.contains("routing")
            });
        if needs_alias_lookup
            && let Some(aliases) = self.client.get_alias(&self.index).await?
            && let Some(entries) = aliases.as_object()
            && let Some((index, definition)) = entries
                .iter()
                .find(|(_, def)| def["aliases"][&self.index]["is_write_index"] == true)
                .or_else(|| (entries.len() == 1).then(|| entries.iter().next()).flatten())
        {
            let alias = &definition["aliases"][&self.index];
            let routing: Vec<_> = alias
                .get("index_routing")
                .or_else(|| alias.get("routing"))
                .and_then(Value::as_str)
                .or(self.routing.as_deref())
                .map(|value| ("routing", value))
                .into_iter()
                .collect();
            response = self
                .client
                .send(Method::POST, &target(index, "_mget")?, &routing, Body::Json(&body))
                .await?;
        }
        let items = response.json["docs"]
            .as_array()
            .filter(|items| items.len() == ids.len())
            .ok_or(Error::InvalidResponse(
                "patch multi-get item count differs from request",
            ))?;
        for (id, item) in ids.iter().copied().zip(items) {
            if !item["error"].is_null() {
                if !self.require_alias && item["error"]["type"] == "index_not_found_exception" {
                    continue;
                }
                return Err(response.multi_get_item_error(item));
            }
            if item["_id"] != id {
                return Err(Error::InvalidResponse(
                    "patch multi-get returned a different document ID",
                ));
            }
            let snapshot = match item["found"].as_bool() {
                Some(false) => Snapshot::Missing,
                Some(true) => {
                    let source = item.get("_source").filter(|source| source.is_object()).ok_or_else(|| {
                        engine_error(400, json!({"type":"illegal_argument_exception","reason":format!("Cannot patch document '{id}' without _source.")}))
                    })?;
                    let revision = Revision {
                        sequence_number: item["_seq_no"]
                            .as_u64()
                            .ok_or(Error::InvalidResponse("missing patch sequence number"))?,
                        primary_term: item["_primary_term"]
                            .as_u64()
                            .ok_or(Error::InvalidResponse("missing patch primary term"))?,
                    };
                    let index = item["_index"]
                        .as_str()
                        .ok_or(Error::InvalidResponse("missing patch write index"))?;
                    Snapshot::Found {
                        source: source.clone(),
                        revision,
                        index: index.into(),
                    }
                }
                None => return Err(Error::InvalidResponse("missing patch multi-get found flag")),
            };
            snapshots.insert(id.into(), snapshot);
        }
        Ok(snapshots)
    }
}
