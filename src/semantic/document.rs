use std::collections::HashMap;

use serde_json::{Value, json};

use super::{
    EmbedInput, EmbeddingMode, EmbeddingProvider, EmbeddingValue, FieldKind, ImageInput, Result, SemanticError,
    SemanticField, Strategy, VectorField, flatten_scalars, is_blank, provider::checked_batch,
};
use crate::vector::scale;
use crate::{search::Properties, source::document_values};

struct Work<'a> {
    document: usize,
    field: &'a SemanticField,
    vector: &'a VectorField,
    name: String,
    strategy: Strategy,
    boost: Option<f64>,
    input: EmbedInput,
    output: Vec<f64>,
}

/// Clone and embed source documents. Use `changed_paths` for partial writes
/// after merging their source. It identifies exactly the fields to rebuild.
pub async fn embed_documents(
    documents: &[Value],
    fields: &[SemanticField],
    apis: &HashMap<String, &dyn EmbeddingProvider>,
    changed_paths: Option<&[Vec<String>]>,
) -> Result<Vec<Value>> {
    if apis.is_empty() || fields.is_empty() {
        return Ok(documents.to_vec());
    }
    if changed_paths.is_some_and(|paths| paths.len() != documents.len()) {
        return Err(SemanticError::Configuration(
            "Supply changed paths for each document.".into(),
        ));
    }
    let mut documents = documents.to_vec();
    let mut patches = Vec::new();
    for (index, document) in documents.iter_mut().enumerate() {
        let paths = changed_paths.map(|paths| &paths[index]);
        for field in fields {
            if let FieldKind::Combo(sources) = &field.kind
                && !field.vectors.is_empty()
                && paths.is_none_or(|paths| paths.contains(&field.path))
                && (paths.is_some() || supplied_vectors(document.get("_embeddings"), field).is_none())
            {
                populate_combo(document, &field.path, sources, paths.is_some(), None);
            }
        }
        patches.push(paths.map(|paths| EmbeddingPatch {
            paths: paths.clone(),
            supplied: None,
        }));
    }
    embed_prepared(&mut documents, fields, apis, &patches, None).await?;
    Ok(documents)
}

fn supplied_vectors<'a>(embeddings: Option<&'a Value>, field: &SemanticField) -> Option<&'a Value> {
    let stored = crate::source::source_values(embeddings?, &field.path)
        .first()
        .copied()?;
    field
        .named_vectors()
        .all(|(_, name)| stored[name].as_array().is_some_and(|v| !v.is_empty()))
        .then_some(stored)
}

pub(crate) struct EmbeddingPatch<'a> {
    pub paths: Vec<String>,
    pub supplied: Option<&'a Value>,
}

pub(crate) async fn embed_prepared(
    documents: &mut [Value],
    fields: &[SemanticField],
    apis: &HashMap<String, &dyn EmbeddingProvider>,
    patches: &[Option<EmbeddingPatch<'_>>],
    properties: Option<&Properties>,
) -> Result<()> {
    if apis.is_empty() || fields.is_empty() {
        return Ok(());
    }

    let mut work = Vec::new();
    for (index, document) in documents.iter_mut().enumerate() {
        for field in fields {
            let partial = patches[index].as_ref();
            if partial.is_some_and(|patch| !patch.paths.contains(&field.path)) || field.vectors.is_empty() {
                continue;
            }

            let supplied = match partial {
                Some(patch) => patch.supplied,
                None => document.get("_embeddings"),
            };
            if supplied_vectors(supplied, field).is_some() {
                if field.path.contains('.')
                    && let Some(vectors) = document["_embeddings"]
                        .as_object_mut()
                        .and_then(|object| object.shift_remove(&field.path))
                {
                    put_path(document, &format!("_embeddings.{}", field.path), vectors);
                }
                continue;
            }

            let mut values = Vec::new();
            let source = document_values(document, &field.path, properties);
            for value in &source {
                if field.kind == FieldKind::Completion {
                    for item in value
                        .as_array()
                        .map_or_else(|| vec![*value], |items| items.iter().collect())
                    {
                        flatten_scalars(item.get("input").unwrap_or(item), &mut values);
                    }
                } else {
                    flatten_scalars(value, &mut values);
                }
            }
            values.retain(|value| !is_blank(value));
            if values.is_empty() {
                if partial.is_some() || !source.is_empty() {
                    put_path(document, &format!("_embeddings.{}", field.path), Value::Null);
                }
                continue;
            }

            if partial.is_none() {
                put_path(document, &format!("_embeddings.{}", field.path), json!({}));
            }
            let images = if field.kind == FieldKind::Image {
                Some(
                    values
                        .iter()
                        .map(|value| ImageInput::parse(value).map(EmbeddingValue::Image))
                        .collect::<Result<Vec<_>>>()?,
                )
            } else {
                None
            };
            for (vector, name) in field.named_vectors() {
                let strategy = if images.is_some() && vector.strategy() == Strategy::Concatenate {
                    Strategy::Average
                } else {
                    vector.strategy()
                };
                let boost = vector
                    .boosted_by
                    .as_deref()
                    .map(|path| embedding_boost(document, properties, &field.path, path))
                    .transpose()?;
                let inputs = images.clone().unwrap_or_else(|| {
                    strategy
                        .prepare(&values)
                        .into_iter()
                        .map(EmbeddingValue::Text)
                        .collect()
                });
                for input in inputs {
                    work.push(Work {
                        document: index,
                        field,
                        vector,
                        name: name.clone(),
                        strategy,
                        boost,
                        input: EmbedInput::with_value(input, Some(vector.dimensions)),
                        output: Vec::new(),
                    });
                }
            }
        }
    }

    type BatchKey<'a> = (&'a str, usize, bool);
    let mut groups: Vec<(BatchKey<'_>, Vec<usize>)> = Vec::new();
    for (index, item) in work.iter().enumerate() {
        let key = (
            item.vector.api.as_deref().unwrap_or("default"),
            item.vector.dimensions,
            item.field.kind == FieldKind::Image,
        );
        if let Some((_, indices)) = groups.iter_mut().find(|(group, _)| *group == key) {
            indices.push(index);
        } else {
            groups.push((key, vec![index]));
        }
    }
    for ((api, _, _), indices) in groups {
        let provider = apis
            .get(api)
            .ok_or_else(|| SemanticError::Configuration(format!("Embeddings API '{api}' is not registered.")))?;
        for chunk in indices.chunks(provider.max_batch_size().clamp(1, 100)) {
            let inputs: Vec<_> = chunk.iter().map(|index| work[*index].input.clone()).collect();
            for (index, vector) in chunk
                .iter()
                .zip(checked_batch(*provider, &inputs, EmbeddingMode::Document).await?)
            {
                work[*index].output = vector;
            }
        }
    }

    for group in work
        .chunk_by(|a, b| a.document == b.document && std::ptr::eq(a.field, b.field) && std::ptr::eq(a.vector, b.vector))
    {
        let first = &group[0];
        let vectors: Vec<_> = group.iter().map(|entry| entry.output.clone()).collect();
        let document = &mut documents[first.document];
        let mut stored = first.strategy.format(&vectors, first.vector.normalize)?;
        if let Some(factor) = first.boost {
            if !first.vector.normalize || factor >= f32::MIN_POSITIVE as f64 {
                if first.strategy == Strategy::ScriptScore {
                    for item in stored.as_array_mut().expect("script score stores a vector list") {
                        scale_stored_vector(&mut item["vector"], factor);
                    }
                } else {
                    scale_stored_vector(&mut stored, factor);
                }
            }
        }
        put_path(
            document,
            &format!("_embeddings.{}.{}", first.field.path, first.name),
            stored,
        );
    }
    Ok(())
}

fn embedding_boost(document: &Value, properties: Option<&Properties>, field: &str, path: &str) -> Result<f64> {
    if let Some(properties) = properties {
        let (mapped, _) = properties.resolve(path).ok_or_else(|| {
            SemanticError::Configuration(format!(
                "Boost field '{path}' referenced by semantic field '{field}' does not exist in properties"
            ))
        })?;
        if !matches!(
            mapped.ty(),
            "byte"
                | "short"
                | "integer"
                | "long"
                | "float"
                | "half_float"
                | "double"
                | "scaled_float"
                | "unsigned_long"
        ) {
            return Err(SemanticError::Configuration(format!(
                "Boost field '{path}' must be a Number type (float/double/integer). Got: {}",
                mapped.ty()
            )));
        }
    }
    let values = document_values(document, path, properties);
    if values.is_empty() {
        return Err(SemanticError::Configuration(format!(
            "Boost field '{path}' is not present in document for semantic field '{field}'"
        )));
    }
    let value = match values.as_slice() {
        [one] => one
            .as_array()
            .filter(|list| list.len() == 1)
            .map_or(*one, |list| &list[0]),
        _ => {
            return Err(SemanticError::Configuration(format!(
                "Boost field '{path}' must contain one number"
            )));
        }
    };
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|number| number.is_finite() && *number > 0.0)
        .ok_or_else(|| {
            SemanticError::Configuration(format!("Boost field '{path}' must be a positive number. Got: {value}"))
        })
}

pub(crate) fn populate_combo(
    document: &mut Value,
    path: &str,
    sources: &[String],
    partial: bool,
    properties: Option<&Properties>,
) {
    let (parent, leaf) = properties
        .and_then(|schema| schema.field_parent(path))
        .or_else(|| path.rsplit_once('.'))
        .unwrap_or(("", path));
    let prefix = if parent.is_empty() {
        String::new()
    } else {
        format!("{parent}.")
    };
    let sources: Vec<_> = sources
        .iter()
        .map(|source| source.strip_prefix(&prefix).unwrap_or(source))
        .collect();
    write_combo(document, parent, leaf, &sources, partial, properties);
}

fn write_combo(
    node: &mut Value,
    parent: &str,
    leaf: &str,
    sources: &[&str],
    partial: bool,
    properties: Option<&Properties>,
) {
    if let Some(items) = node.as_array_mut() {
        for item in items {
            write_combo(item, parent, leaf, sources, false, properties);
        }
        return;
    }
    if !node.is_object() {
        return;
    }
    if parent.is_empty() {
        let text = combo_text(node, sources, properties);
        set_combo(node.as_object_mut().unwrap(), leaf, text, partial);
        return;
    }

    let object = node.as_object_mut().unwrap();
    let keys: Vec<_> = std::iter::once(parent)
        .chain(parent.rmatch_indices('.').map(|(offset, _)| &parent[..offset]))
        .filter(|candidate| object.contains_key(*candidate))
        .collect();
    for key in keys {
        let remaining = parent.get(key.len() + 1..).unwrap_or("");
        let container = properties.and_then(|p| p.0.iter().find(|field| field.name == key));
        if properties.is_some()
            && !container
                .is_some_and(|f| matches!(f.ty(), "object" | "nested") && f.mapping_options()["enabled"] != false)
        {
            continue;
        }
        write_combo(
            &mut object[key],
            remaining,
            leaf,
            sources,
            partial,
            container.map(|f| &f.children),
        );
    }

    let prefix = format!("{parent}.");
    let siblings: serde_json::Map<String, Value> = object
        .iter()
        .filter_map(|(path, value)| path.strip_prefix(&prefix).map(|name| (name.to_owned(), value.clone())))
        .collect();
    if !siblings.is_empty() {
        let text = combo_text(&Value::Object(siblings), sources, None);
        set_combo(object, &format!("{prefix}{leaf}"), text, partial);
    }
}

fn combo_text(node: &Value, sources: &[&str], properties: Option<&Properties>) -> (String, bool) {
    let mut parts = Vec::new();
    let mut all_present = !sources.is_empty();
    for source in sources {
        let values = document_values(node, source, properties);
        all_present &= !values.is_empty();
        for value in values {
            combo_parts(value, &mut parts);
        }
    }
    parts.retain(|part| !part.is_empty());
    (parts.join(" "), all_present)
}

fn set_combo(
    object: &mut serde_json::Map<String, Value>,
    leaf: &str,
    (text, all_present): (String, bool),
    partial: bool,
) {
    if !text.is_empty() {
        object.insert(leaf.to_owned(), json!(text));
    } else if partial && all_present {
        object.insert(leaf.to_owned(), Value::Null);
    } else {
        object.shift_remove(leaf);
    }
}

fn combo_parts(value: &Value, out: &mut Vec<String>) {
    if let Some(items) = value.as_object() {
        for item in items.values() {
            combo_parts(item, out);
        }
    } else if let Some(items) = value.as_array() {
        for item in items {
            combo_parts(item, out);
        }
    } else if let Some(boolean) = value.as_bool() {
        if boolean {
            out.push("1".into());
        }
    } else {
        flatten_scalars(value, out);
    }
}

fn scale_stored_vector(vector: &mut Value, factor: f64) {
    let values: Vec<_> = vector
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_f64)
        .collect();
    *vector = json!(scale(&values, factor));
}

fn put_path(root: &mut Value, path: &str, value: Value) {
    if !root.is_object() {
        *root = json!({});
    }
    let key = std::iter::once(path)
        .chain(path.rmatch_indices('.').map(|(offset, _)| &path[..offset]))
        .find(|key| root.get(*key).is_some())
        .unwrap_or_else(|| path.split_once('.').map_or(path, |(first, _)| first));
    if key == path {
        root[key] = value;
    } else {
        put_path(&mut root[key], &path[key.len() + 1..], value);
    }
}
