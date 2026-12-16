use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{
    Collection, CollectionHook, HookContext,
    patch::{Snapshot, merge_source},
};
use crate::source::document_values;
use crate::{
    engine::{BulkOperation, BulkResponse, Document, Error, response::object},
    semantic::{EmbeddingPatch, FieldKind, ImageInput, embed_prepared, populate_combo},
};

impl Collection {
    pub async fn add(&self, document: Document) -> Result<Document, Error> {
        self.store(document, false).await
    }

    pub async fn replace(&self, document: Document) -> Result<Document, Error> {
        self.store(document, true).await
    }

    async fn store(&self, mut document: Document, replace: bool) -> Result<Document, Error> {
        let context = self.hook_context();
        let hooks = self.begin_hooks(&context).await?;
        self.validate(&document)?;
        self.combos(&mut document.source, false, None);
        self.embed(std::slice::from_mut(&mut document.source), &[None]).await?;
        if !hooks.is_empty() {
            let mut docs = vec![document];
            for hook in &hooks {
                hook.process_batch_async(&mut docs, &context).await?;
                if docs.is_empty() {
                    return Err(Error::InvalidInput("single document hook returned no documents"));
                }
                docs.truncate(1);
            }
            document = docs.pop().unwrap();
        }
        let source = document.source.clone();
        let id = document.id.clone();
        let operation = if replace && id.is_some() {
            BulkOperation::Index { id, source }
        } else {
            BulkOperation::Create { id, source }
        };
        let response = self
            .client
            .bulk(&self.index, &[operation], self.refresh, self.require_alias)
            .await?;
        let item = response.items.first().expect("single write returns one item");
        document.id = item.id.clone().or(document.id);
        document.index = item.index.clone();
        for hook in hooks {
            if let Err(error) = hook.after_batch_async(std::slice::from_ref(&document), &context).await {
                return Err(response.interrupted(error));
            }
        }
        Ok(document)
    }

    fn validate(&self, document: &Document) -> Result<(), Error> {
        object(&document.source)?;
        if document.id.as_deref() == Some("") {
            return Err(Error::InvalidInput("document ID must be nonempty"));
        }
        self.properties
            .validate_document_for(&document.source, self.client.engine())
            .map_err(Error::Validation)?;
        for field in &self.semantic_fields {
            if field.kind != FieldKind::Image || field.vectors.is_empty() {
                continue;
            }
            for value in document_values(&document.source, &field.path, Some(&self.properties)) {
                validate_image(&field.path, value)?;
            }
        }
        Ok(())
    }

    fn needs_current(&self, source: &Value) -> bool {
        let present = |path: &str| !document_values(source, path, Some(&self.properties)).is_empty();
        let combos = self.combo_definitions();
        for (path, sources) in &combos {
            let independent = combos.len() == 1
                && sources.len() == 1
                && !sources[0].contains('.')
                && !path.contains('.')
                && self
                    .properties
                    .resolve(&sources[0])
                    .is_some_and(|(f, _)| f.ty() == "text")
                && self
                    .semantic_fields
                    .iter()
                    .filter(|field| field.path == *path)
                    .flat_map(|field| &field.vectors)
                    .all(|vector| vector.boosted_by.is_none());
            if !independent && self.combo_paths(path, sources).iter().any(|path| present(path)) {
                return true;
            }
        }
        for field in &self.semantic_fields {
            if self.generate_embeddings
                && self.providers.embeddings().next().is_some()
                && field
                    .vectors
                    .iter()
                    .filter_map(|v| v.boosted_by.as_deref())
                    .any(|boost| present(boost) || present(&field.path))
            {
                return true;
            }
        }
        self.properties.fields().iter().any(|(path, field)| {
            (field.ty() == "geo_point" || field.ty().ends_with("_range"))
                && document_values(source, path, Some(&self.properties))
                    .iter()
                    .any(|v| v.is_object())
        })
    }

    fn combos(&self, source: &mut Value, partial: bool, patch: Option<(&Value, &Value)>) {
        let schema = (!self.properties.0.is_empty()).then_some(&self.properties);
        for (path, sources) in self.combo_definitions() {
            if let Some((before, changes)) = patch
                && !self.combo_paths(&path, sources).iter().any(|path| {
                    !document_values(changes, path, schema).is_empty()
                        || document_values(before, path, schema) != document_values(source, path, schema)
                })
            {
                continue;
            }
            populate_combo(source, &path, sources, partial, schema);
        }
    }

    fn combo_definitions(&self) -> Vec<(String, &[String])> {
        let mut definitions: Vec<_> = self
            .semantic_fields
            .iter()
            .filter_map(|field| {
                let FieldKind::Combo(sources) = &field.kind else {
                    return None;
                };
                Some((field.path.clone(), sources.as_slice()))
            })
            .collect();
        for (path, field) in self.properties.fields() {
            if let Some(sources) = field.combo_sources()
                && !definitions.iter().any(|(defined, _)| *defined == path)
            {
                definitions.push((path, sources));
            }
        }
        definitions
    }

    fn combo_paths(&self, path: &str, sources: &[String]) -> Vec<String> {
        let parent = self
            .properties
            .field_parent(path)
            .or_else(|| path.rsplit_once('.'))
            .map(|(parent, _)| parent)
            .unwrap_or_default();
        let prefix = if parent.is_empty() {
            String::new()
        } else {
            format!("{parent}.")
        };
        sources
            .iter()
            .map(|path| {
                if path.starts_with(&prefix) {
                    path.clone()
                } else {
                    format!("{prefix}{path}")
                }
            })
            .collect()
    }

    async fn embed(&self, sources: &mut [Value], patches: &[Option<EmbeddingPatch<'_>>]) -> Result<(), Error> {
        if !self.generate_embeddings || self.semantic_fields.is_empty() {
            return Ok(());
        }
        let providers: HashMap<_, _> = self.providers.embeddings().collect();
        if providers.is_empty() {
            return Ok(());
        }
        let schema = (!self.properties.0.is_empty()).then_some(&self.properties);
        embed_prepared(sources, &self.semantic_fields, &providers, patches, schema)
            .await
            .map_err(|error| Error::Embedding(Box::new(error)))
    }

    /// Merge supplied fields into existing documents and create missing documents.
    /// Derived values that depend on stored fields use an optimistic concurrency check.
    pub async fn merge(&self, documents: &[Document]) -> Result<BulkResponse, Error> {
        let mut result = BulkResponse::default();
        if documents.is_empty() {
            return Ok(result);
        }
        let context = self.hook_context();
        let hooks = self.begin_hooks(&context).await?;
        let mut written = Vec::new();
        let mut reads = Vec::with_capacity(documents.len());
        let mut contextual = HashSet::new();
        for doc in documents {
            self.validate(doc)?;
            let id = doc.id.as_deref().filter(|_| self.needs_current(&doc.source));
            reads.push(id);
            if let Some(id) = id {
                contextual.insert(id);
            }
        }

        // A later patch to the same ID must read after its preceding write.
        let mut seen = HashSet::new();
        let mut start = 0;
        for (pos, document) in documents.iter().enumerate() {
            if let Some(id) = document.id.as_deref()
                && contextual.contains(id)
                && !seen.insert(id)
            {
                let batch = self
                    .write_batch(
                        &documents[start..pos],
                        &reads[start..pos],
                        &context,
                        &hooks,
                        &mut written,
                    )
                    .await;
                append_batch(&mut result, batch)?;
                seen.clear();
                seen.insert(id);
                start = pos;
            }
        }
        let batch = self
            .write_batch(&documents[start..], &reads[start..], &context, &hooks, &mut written)
            .await;
        append_batch(&mut result, batch)?;
        for hook in hooks {
            if let Err(error) = hook.after_batch_async(&written, &context).await {
                return Err(result.interrupted(error));
            }
        }
        Ok(result)
    }

    async fn write_batch(
        &self,
        docs: &[Document],
        reads: &[Option<&str>],
        context: &HookContext<'_>,
        hooks: &[&dyn CollectionHook],
        written: &mut Vec<Document>,
    ) -> Result<BulkResponse, Error> {
        let ids = reads.iter().copied().flatten().collect::<Vec<_>>();
        let mut snapshots = self.snapshots(&ids).await?;
        let mut sources = Vec::with_capacity(docs.len());
        let mut patches = Vec::with_capacity(docs.len());
        for doc in docs {
            let snapshot = doc.id.as_ref().and_then(|id| snapshots.get(id));
            if let Some(Snapshot::Found { source: before, .. }) = snapshot {
                let mut merged = before.clone();
                merge_source(&mut merged, &doc.source, Some(&self.properties));
                self.combos(&mut merged, false, Some((before, &doc.source)));
                let schema = Some(&self.properties);
                let present = |path: &str| !document_values(&doc.source, path, schema).is_empty();
                let paths = self
                    .semantic_fields
                    .iter()
                    .filter(|f| {
                        present(&f.path)
                            || document_values(before, &f.path, schema) != document_values(&merged, &f.path, schema)
                            || f.vectors.iter().filter_map(|v| v.boosted_by.as_deref()).any(present)
                    })
                    .map(|f| f.path.clone())
                    .collect();
                patches.push(Some(EmbeddingPatch {
                    paths,
                    supplied: doc.source.get("_embeddings"),
                }));
                sources.push(merged);
            } else {
                let mut source = doc.source.clone();
                self.combos(&mut source, doc.id.is_some() && snapshot.is_none(), None);
                sources.push(source);
                patches.push(None);
            }
        }

        self.embed(&mut sources, &patches).await?;
        let mut prepared: Vec<Document> = docs
            .iter()
            .zip(sources)
            .map(|(doc, source)| Document {
                id: doc.id.clone(),
                index: doc.index.clone(),
                source,
            })
            .collect();
        let pre_hook_ids: Vec<Option<String>> = if !hooks.is_empty() && !snapshots.is_empty() {
            prepared.iter().map(|doc| doc.id.clone()).collect()
        } else {
            Vec::new()
        };
        for hook in hooks {
            hook.process_batch_async(&mut prepared, context).await?;
        }
        if !hooks.is_empty() {
            let mut seen_snapshotted = HashSet::new();
            for (pos, doc) in prepared.iter().enumerate() {
                object(&doc.source)?;
                if doc.id.as_deref() == Some("") {
                    return Err(Error::InvalidInput("document ID must be nonempty"));
                }
                if let Some(id) = doc.id.as_deref()
                    && snapshots.contains_key(id)
                {
                    if !seen_snapshotted.insert(id) {
                        return Err(Error::InvalidInput(
                            "collection hook created duplicate ID for a snapshotted document",
                        ));
                    }
                    if pre_hook_ids.len() == prepared.len() && pre_hook_ids[pos].as_deref() != Some(id) {
                        return Err(Error::InvalidInput(
                            "collection hook cannot assign a snapshotted document ID to another document",
                        ));
                    }
                }
                if pre_hook_ids.len() == prepared.len()
                    && let Some(orig) = pre_hook_ids[pos].as_deref()
                    && matches!(snapshots.get(orig), Some(Snapshot::Found { .. }))
                    && doc.id.as_deref() != Some(orig)
                {
                    return Err(Error::InvalidInput(
                        "collection hook cannot change the ID of a snapshotted document",
                    ));
                }
            }
        }

        let start = written.len();
        if !hooks.is_empty() {
            written.extend_from_slice(&prepared);
        }
        let operations: Vec<_> = prepared
            .into_iter()
            .map(|doc| match doc.id {
                None => Ok(BulkOperation::Create {
                    id: None,
                    source: doc.source,
                }),
                Some(id) => match snapshots.remove(&id) {
                    Some(snapshot) => snapshot.write(id, doc.source),
                    None => Ok(BulkOperation::upsert(id, doc.source)),
                },
            })
            .collect::<Result<_, _>>()?;
        let response = self
            .client
            .bulk(&self.index, &operations, self.refresh, self.require_alias)
            .await?;
        for (doc, item) in written[start..].iter_mut().zip(&response.items) {
            doc.id = item.id.clone().or_else(|| doc.id.take());
            doc.index.clone_from(&item.index);
        }
        Ok(response)
    }
}

fn validate_image(path: &str, value: &Value) -> Result<(), Error> {
    match value {
        Value::Null => Ok(()),
        Value::Array(values) => values.iter().try_for_each(|value| validate_image(path, value)),
        Value::String(input) => ImageInput::parse(input).map(|_| ()).map_err(|error| {
            Error::Validation(format!(
                "Document validation failed: The field {path} contains an invalid image source. {error}"
            ))
        }),
        _ => Err(Error::Validation(format!(
            "Document validation failed: The field {path} mapped as image must be an HTTP(S) URL, image data URI, or base64-encoded image"
        ))),
    }
}

fn append_batch(result: &mut BulkResponse, batch: Result<BulkResponse, Error>) -> Result<(), Error> {
    match batch {
        Ok(mut batch) => result.items.append(&mut batch.items),
        Err(Error::Bulk(mut failed)) => {
            result.items.append(&mut failed.items);
            return Err(Error::Bulk(Box::new(std::mem::take(result))));
        }
        Err(Error::BulkInterrupted { mut partial, cause }) => {
            result.items.append(&mut partial.items);
            return Err(Error::BulkInterrupted {
                partial: Box::new(std::mem::take(result)),
                cause,
            });
        }
        Err(error) if result.items.is_empty() => return Err(error),
        Err(error) => {
            return Err(Error::BulkInterrupted {
                partial: Box::new(std::mem::take(result)),
                cause: Box::new(error),
            });
        }
    }
    Ok(())
}
