//! Assertions against index metadata and documents.

use serde_json::{Map, Value, json};

use crate::engine::{
    Client, Document, Error, IndexMetadata, normalized_settings, response_value, same_setting,
};

pub struct IndexAssertions<'a> {
    client: &'a Client,
    target: &'a str,
}

impl<'a> IndexAssertions<'a> {
    pub fn new(client: &'a Client, target: &'a str) -> Self {
        Self { client, target }
    }

    /// Resolve exactly one index and inspect its settings, mappings, and analysis.
    pub async fn inspect(&self, params: &[(&str, &str)]) -> Result<MetadataAssertions, Error> {
        let params = self.parameters(params);
        let index = self
            .client
            .resolve_index_with_params(self.target, &params)
            .await?
            .ok_or_else(|| mismatch(self.target, "one matching index", false))?;
        Ok(MetadataAssertions::new(index))
    }

    pub async fn assert_exists(&self, expected: bool) -> Result<(), Error> {
        let matched = self
            .client
            .get_index_with_params(self.target, &self.parameters(&[]))
            .await?
            .is_some();
        if matched == expected {
            return Ok(());
        }
        Err(mismatch(self.target, "index existence", expected))
    }

    pub async fn assert_count(&self, expected: u64) -> Result<(), Error> {
        let actual = self.client.count(self.target, None).await?;
        if actual == expected {
            return Ok(());
        }
        Err(mismatch(self.target, "document count", expected))
    }

    /// Assert whether at least one document satisfies every query clause.
    pub async fn assert_match(&self, clauses: &[Value], expected: bool) -> Result<(), Error> {
        let query = json!({"bool":{"filter":clauses}});
        let actual = self.client.count(self.target, Some(&query)).await? != 0;
        if actual == expected {
            return Ok(());
        }
        Err(mismatch(self.target, "matching document", expected))
    }

    /// Assert existence by assigned ID. Dot-only IDs use the multi-get body.
    pub async fn assert_document(&self, document: &Document, expected: bool) -> Result<(), Error> {
        let id = document
            .id
            .as_deref()
            .filter(|id| !id.is_empty())
            .ok_or(Error::InvalidInput(
                "document assertion requires an assigned ID",
            ))?;
        if self.client.document_exists(self.target, id).await? == expected {
            return Ok(());
        }
        Err(mismatch(
            self.target,
            &format!("document {id} existence"),
            expected,
        ))
    }

    fn parameters<'p>(&self, params: &[(&'p str, &'p str)]) -> Vec<(&'p str, &'p str)> {
        let mut query = params.to_vec();
        for (key, value) in [
            ("expand_wildcards", "open,hidden"),
            ("allow_no_indices", "true"),
        ] {
            if !params.iter().any(|(param, _)| *param == key) {
                query.push((key, value));
            }
        }
        query
    }
}

pub struct MetadataAssertions {
    metadata: IndexMetadata,
    settings: Map<String, Value>,
}

impl MetadataAssertions {
    pub fn new(metadata: IndexMetadata) -> Self {
        let settings = normalized_settings(&metadata.raw["settings"]);
        Self { metadata, settings }
    }

    pub fn metadata(&self) -> &IndexMetadata {
        &self.metadata
    }

    pub fn assert_setting(&self, name: &str, expected: &Value) -> Result<(), Error> {
        let name = name.strip_prefix("index.").unwrap_or(name);
        self.require(name, self.settings.get(name), expected, same_setting)
    }

    pub fn assert_pipeline(&self, expected: Option<&str>) -> Result<(), Error> {
        let pipeline = self
            .settings
            .get("default_pipeline")
            .and_then(Value::as_str)
            .filter(|pipeline| *pipeline != "_none");
        if pipeline == expected {
            return Ok(());
        }
        Err(mismatch(
            &self.metadata.name,
            "default ingest pipeline",
            expected.unwrap_or("_none"),
        ))
    }

    pub fn assert_mapped(&self, expected: bool) -> Result<(), Error> {
        let mapped = self.metadata.raw["mappings"]
            .as_object()
            .is_some_and(|map| !map.is_empty());
        if mapped == expected {
            return Ok(());
        }
        Err(mismatch(&self.metadata.name, "mapping presence", expected))
    }

    pub fn assert_component(&self, kind: &str, name: &str, expected: bool) -> Result<(), Error> {
        if self.analysis_component(kind, name).is_some() == expected {
            return Ok(());
        }
        Err(mismatch(
            &self.metadata.name,
            &format!("{kind} {name} presence"),
            expected,
        ))
    }

    pub fn assert_component_eq(
        &self,
        kind: &str,
        name: &str,
        expected: &Value,
    ) -> Result<(), Error> {
        self.require(
            &format!("{kind} {name}"),
            self.analysis_component(kind, name),
            expected,
            same_setting,
        )
    }

    pub fn assert_component_setting(
        &self,
        kind: &str,
        name: &str,
        key: &str,
        expected: &Value,
    ) -> Result<(), Error> {
        let actual = self
            .analysis_component(kind, name)
            .and_then(|component| component.get(key));
        self.require(
            &format!("{kind} {name} {key}"),
            actual,
            expected,
            same_setting,
        )
    }

    /// Read analysis settings that the engine may return as one string or a list.
    pub fn analysis_list(&self, kind: &str, name: &str, key: &str) -> Result<Vec<&str>, Error> {
        let component = self.analysis_component(kind, name).ok_or_else(|| {
            mismatch(
                &self.metadata.name,
                &format!("{kind} {name} presence"),
                true,
            )
        })?;
        match component.get(key) {
            None | Some(Value::Null) => Ok(vec![]),
            Some(Value::String(value)) => Ok(vec![value.as_str()]),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| {
                    value.as_str().ok_or(Error::InvalidResponse(
                        "expected an analysis list of strings",
                    ))
                })
                .collect(),
            _ => Err(Error::InvalidResponse(
                "expected a string or list in the analysis setting",
            )),
        }
    }

    pub fn assert_analysis_list(
        &self,
        kind: &str,
        name: &str,
        key: &str,
        expected: &[&str],
    ) -> Result<(), Error> {
        if self.analysis_list(kind, name, key)? == expected {
            return Ok(());
        }
        Err(mismatch(
            &self.metadata.name,
            &format!("{kind} {name} {key}"),
            json!(expected),
        ))
    }

    pub fn assert_property(&self, path: &str) -> Result<(), Error> {
        self.property(path).map(drop)
    }

    pub fn assert_property_eq(&self, path: &str, key: &str, expected: &Value) -> Result<(), Error> {
        let actual = response_value(self.property(path)?, key);
        self.require(&format!("{path}.{key}"), actual, expected, Value::eq)
    }

    pub fn assert_embedding_eq(&self, path: &str, expected: &Value) -> Result<(), Error> {
        let fields = &self.metadata.raw["mappings"]["properties"]["_embeddings"]["properties"];
        self.require(path, response_value(fields, path), expected, same_setting)
    }

    fn property(&self, path: &str) -> Result<&Value, Error> {
        property(&self.metadata.raw["mappings"]["properties"], path).ok_or_else(|| {
            mismatch(
                &self.metadata.name,
                &format!("mapping property {path} presence"),
                true,
            )
        })
    }

    fn analysis_component(&self, kind: &str, name: &str) -> Option<&Value> {
        self.settings.get("analysis")?.get(kind)?.get(name)
    }

    fn require(
        &self,
        key: &str,
        actual: Option<&Value>,
        expected: &Value,
        equal: impl FnOnce(&Value, &Value) -> bool,
    ) -> Result<(), Error> {
        if actual.is_some_and(|actual| equal(expected, actual)) {
            return Ok(());
        }
        Err(mismatch(&self.metadata.name, key, expected))
    }
}

fn property<'a>(fields: &'a Value, path: &str) -> Option<&'a Value> {
    if let Some(value) = fields.get(path) {
        return Some(value);
    }
    for (offset, _) in path.rmatch_indices('.') {
        if let Some(field) = fields.get(&path[..offset]) {
            for children in ["properties", "fields"] {
                if let Some(resolved) = property(&field[children], &path[offset + 1..]) {
                    return Some(resolved);
                }
            }
        }
    }
    None
}

fn mismatch(index: &str, assertion: &str, expected: impl std::fmt::Display) -> Error {
    Error::Validation(format!(
        "index '{index}': expected {assertion} to match {expected}"
    ))
}
