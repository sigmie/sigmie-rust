use serde_json::{Map, Value, json};

use super::{Error, response::object};

pub(super) const CONTENT_BLOCKS: [&str; 2] = ["blocks.read", "blocks.write"];
pub(super) const METADATA_BLOCKS: [&str; 3] = ["blocks.read_only", "blocks.read_only_allow_delete", "blocks.metadata"];
pub(super) const UPDATE_RECORD: &str = "_sigmie_update";
pub(super) const REBUILD_KEYS: [&str; 5] = [
    "rebuild_of",
    "rebuild_replicas",
    "rebuild_refresh",
    "rebuild_targets",
    "rebuild_deferred_blocks",
];

/// An engine-specific index definition. Settings accept flat and nested index keys.
#[derive(Clone, Debug)]
pub struct IndexDefinition {
    settings: Map<String, Value>,
    mappings: Value,
}

impl IndexDefinition {
    pub fn new(settings: &Value, mappings: &Value) -> Result<Self, Error> {
        object(settings)?;
        object(mappings)?;
        let mut settings = normalized_settings(settings);
        if settings.get("analysis").is_some_and(|analysis| !analysis.is_object()) {
            return Err(Error::InvalidInput("expected an index analysis settings object"));
        }
        for key in ["number_of_shards", "number_of_replicas"] {
            if let Some(value) = settings.get(key).filter(|value| !value.is_null()) {
                let Some(count) = unsigned(value).filter(|count| key != "number_of_shards" || *count > 0) else {
                    return Err(Error::InvalidInput("invalid index shard or replica count"));
                };
                settings.insert(key.into(), json!(count));
            } else {
                settings.remove(key);
            }
        }
        let mut mappings = mappings.clone();
        strip_update_record(mappings.as_object_mut().expect("mappings must be an object"));
        Ok(Self { settings, mappings })
    }

    pub fn settings(&self) -> &Map<String, Value> {
        &self.settings
    }

    pub fn mappings(&self) -> &Value {
        &self.mappings
    }

    /// Apply one setting after the current definition, regardless of its index prefix.
    /// A null shard or replica count leaves the configured count in place.
    pub fn with_setting(mut self, name: &str, value: Value) -> Result<Self, Error> {
        let name = name.strip_prefix("index.").unwrap_or(name);
        if value.is_null() && matches!(name, "number_of_shards" | "number_of_replicas") {
            return Ok(self);
        }
        insert_setting(&mut self.settings, name, &value);
        Self::new(&Value::Object(self.settings), &self.mappings)
    }

    /// Compare the requested settings and mapping with a physical index's metadata.
    /// Engines add their own defaults and runtime fields to the returned settings.
    pub fn matches(&self, raw: &Value) -> bool {
        self.matches_for(raw, false)
    }

    /// Compare the requested settings and mapping with a physical index's metadata,
    /// ignoring shard and replica settings when targeting a serverless cluster.
    pub fn matches_for(&self, raw: &Value, serverless: bool) -> bool {
        let actual = normalized_settings(&raw["settings"]);
        self.settings.iter().all(|(key, expected)| {
            if serverless && matches!(key.as_str(), "number_of_shards" | "number_of_replicas") {
                return true;
            }
            actual.get(key).map_or_else(
                || {
                    (expected == false || expected == "false")
                        && (CONTENT_BLOCKS.contains(&key.as_str()) || METADATA_BLOCKS.contains(&key.as_str()))
                },
                |value| same_setting(expected, value),
            )
        }) && comparable_mapping(&self.mappings) == comparable_mapping(&raw["mappings"])
    }

    pub(super) fn create_settings(&self, serverless: bool) -> Map<String, Value> {
        let mut settings = self.settings.clone();
        if serverless {
            settings.remove("number_of_shards");
            settings.remove("number_of_replicas");
        } else {
            settings.entry("number_of_shards").or_insert(json!(1));
            settings.entry("number_of_replicas").or_insert(json!(2));
        }
        settings
    }
}

fn comparable_mapping(mapping: &Value) -> Map<String, Value> {
    let mut mapping = mapping.as_object().cloned().unwrap_or_default();
    strip_update_record(&mut mapping);
    if let Some(meta) = mapping.get_mut("_meta").and_then(Value::as_object_mut) {
        for key in REBUILD_KEYS {
            meta.remove(key);
        }
    }
    if mapping
        .get("_meta")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        mapping.remove("_meta");
    }
    normalize_mapping_fields(&mut mapping);
    mapping
}

fn strip_update_record(mapping: &mut Map<String, Value>) {
    if let Some(meta) = mapping.get_mut("_meta").and_then(Value::as_object_mut)
        && meta.remove(UPDATE_RECORD).is_some()
        && meta.is_empty()
    {
        mapping.remove("_meta");
    }
}

fn normalize_mapping_fields(mapping: &mut Map<String, Value>) {
    for key in ["properties", "fields"] {
        if let Some(fields) = mapping.get_mut(key).and_then(Value::as_object_mut) {
            if fields.is_empty() {
                mapping.remove(key);
            } else {
                fields
                    .values_mut()
                    .filter_map(Value::as_object_mut)
                    .for_each(normalize_mapping_fields);
            }
        }
    }
    // Elasticsearch returns implicit defaults on search-as-you-type fields.
    if mapping.get("type").is_some_and(|kind| kind == "search_as_you_type") {
        if mapping.get("max_shingle_size").is_some_and(|size| size == 3) {
            mapping.remove("max_shingle_size");
        }
        if mapping.get("doc_values").is_some_and(|value| value == false) {
            mapping.remove("doc_values");
        }
    }
}

pub(crate) fn same_setting(expected: &Value, actual: &Value) -> bool {
    if expected == actual {
        return true;
    }
    match (expected, actual) {
        (Value::Object(expected), Value::Object(actual)) => {
            expected.len() == actual.len()
                && expected
                    .iter()
                    .all(|(key, value)| actual.get(key).is_some_and(|actual| same_setting(value, actual)))
        }
        (Value::Array(expected), Value::Array(actual)) => {
            expected.len() == actual.len()
                && expected
                    .iter()
                    .zip(actual)
                    .all(|(expected, actual)| same_setting(expected, actual))
        }
        (Value::Bool(_) | Value::Number(_), Value::String(actual)) => expected.to_string() == *actual,
        (Value::String(expected), Value::Bool(_) | Value::Number(_)) => *expected == actual.to_string(),
        _ => false,
    }
}

pub(crate) fn normalized_settings(settings: &Value) -> Map<String, Value> {
    let mut normalized = Map::new();
    if let Some(nested) = settings["index"].as_object() {
        for (key, value) in nested {
            insert_setting(&mut normalized, key, value);
        }
    }
    if let Some(settings) = settings.as_object() {
        for (key, value) in settings.iter().filter(|(key, _)| key.starts_with("index.")) {
            insert_setting(&mut normalized, &key[6..], value);
        }
        for (key, value) in settings
            .iter()
            .filter(|(key, _)| *key != "index" && !key.starts_with("index."))
        {
            insert_setting(&mut normalized, key, value);
        }
    }
    normalized.retain(|key, _| {
        !matches!(
            key.as_str(),
            "provided_name" | "creation_date" | "creation_date_string" | "uuid" | "version"
        ) && !key.starts_with("version.")
    });
    normalized
}

fn merge_analysis(target: &mut Value, incoming: &Value) {
    if let (Some(dst), Some(src)) = (target.as_object_mut(), incoming.as_object()) {
        for (key, value) in src {
            match dst.get_mut(key) {
                Some(existing) if existing.is_object() && value.is_object() => merge_analysis(existing, value),
                _ => {
                    dst.insert(key.clone(), value.clone());
                }
            }
        }
    } else {
        *target = incoming.clone();
    }
}

fn insert_setting(settings: &mut Map<String, Value>, key: &str, value: &Value) {
    if let Some(path) = key.strip_prefix("analysis.") {
        let mut current = settings.entry("analysis").or_insert_with(|| json!({}));
        let mut parts = path.split('.').peekable();
        while let Some(part) = parts.next() {
            if !current.is_object() {
                *current = json!({});
            }
            if parts.peek().is_none() {
                if current[part].is_object() && value.is_object() {
                    merge_analysis(&mut current[part], value);
                } else {
                    current[part] = value.clone();
                }
                return;
            }
            current = &mut current[part];
        }
    }
    if key == "analysis" {
        if let Some(existing) = settings.get_mut("analysis")
            && existing.is_object()
            && value.is_object()
        {
            merge_analysis(existing, value);
            return;
        }
        settings.insert(key.into(), value.clone());
        return;
    }
    if let Some(nested) = value.as_object() {
        for (part, value) in nested {
            insert_setting(settings, &format!("{key}.{part}"), value);
        }
        return;
    }
    settings.insert(key.into(), value.clone());
}

pub(super) fn enabled(value: &Value) -> bool {
    value == true || value == "true"
}

pub(super) fn write_blocked(index: &Value) -> bool {
    normalized_settings(&index["settings"])
        .get("blocks.write")
        .is_some_and(enabled)
}

pub(super) fn unsigned(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}
