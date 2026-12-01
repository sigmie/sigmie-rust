use std::collections::HashMap;

use serde_json::{Value, json};

use crate::vector::scale;
use super::{EmbedInput, EmbeddingMode, EmbeddingProvider, FieldKind, Result, SemanticError, SemanticField, Strategy, VectorField, flatten_scalars, is_blank, provider::checked_batch, source_values};

struct Work<'a> {
    document: usize,
    field: &'a SemanticField,
    vector: &'a VectorField,
    name: String,
    strategy: Strategy,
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
    let mut documents = documents.to_vec();
    if apis.is_empty() || fields.is_empty() {
        return Ok(documents);
    }
    if changed_paths.is_some_and(|paths| paths.len() != documents.len()) {
        return Err(SemanticError::Configuration("Supply changed paths for each document.".into()));
    }

    let mut work = Vec::new();
    for (index, document) in documents.iter_mut().enumerate() {
        for field in fields {
            let partial = changed_paths.map(|paths| &paths[index]);
            if partial.is_some_and(|paths| !paths.contains(&field.path)) || field.vectors.is_empty() {
                continue;
            }

            let stored = source_values(&document["_embeddings"], &field.path);
            if let Some(stored) = stored.first().filter(|_| partial.is_none()) {
                if field.named_vectors().all(|(_, name)| {
                    let value = &stored[name];
                    value.as_array().is_some_and(|array| !array.is_empty())
                }) {
                    continue;
                }
            }

            let mut values = Vec::new();
            if let FieldKind::Combo(sources) = &field.kind {
                populate_combo(document, &field.path, sources, partial.is_some());
            }
            let source = source_values(document, &field.path);
            for value in &source {
                if field.kind == FieldKind::Completion {
                    for item in value.as_array().map_or_else(|| vec![*value], |items| items.iter().collect()) {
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

            put_path(document, &format!("_embeddings.{}", field.path), json!({}));
            for (vector, name) in field.named_vectors() {
                let strategy = if field.kind == FieldKind::Image && vector.strategy() == Strategy::Concatenate {
                    Strategy::Average
                } else {
                    vector.strategy()
                };
                for text in strategy.prepare(&values) {
                    work.push(Work {
                        document: index,
                        field,
                        vector,
                        name: name.clone(),
                        strategy,
                        input: EmbedInput::new(text, Some(vector.dimensions)),
                        output: Vec::new(),
                    });
                }
            }
        }
    }

    type BatchKey<'a> = (&'a str, usize, bool);
    let mut groups: Vec<(BatchKey<'_>, Vec<usize>)> = Vec::new();
    for (index, item) in work.iter().enumerate() {
        let key = (item.vector.api.as_deref().unwrap_or("default"), item.vector.dimensions, item.field.kind == FieldKind::Image);
        if let Some((_, indices)) = groups.iter_mut().find(|(group, _)| *group == key) {
            indices.push(index);
        } else {
            groups.push((key, vec![index]));
        }
    }
    for ((api, _, _), indices) in groups {
        let provider = apis.get(api).ok_or_else(|| SemanticError::Configuration(format!("Embeddings API '{api}' is not registered.")))?;
        for chunk in indices.chunks(provider.max_batch_size().clamp(1, 100)) {
            let inputs: Vec<_> = chunk.iter().map(|index| work[*index].input.clone()).collect();
            for (index, vector) in chunk.iter().zip(checked_batch(*provider, &inputs, EmbeddingMode::Document).await?) {
                work[*index].output = vector;
            }
        }
    }

    for group in work.chunk_by(|a, b| {
        a.document == b.document && std::ptr::eq(a.field, b.field) && std::ptr::eq(a.vector, b.vector)
    }) {
        let first = &group[0];
        let vectors: Vec<_> = group.iter().map(|entry| entry.output.clone()).collect();
        let document = &mut documents[first.document];
        let mut stored = first.strategy.format(&vectors, first.vector.normalize)?;
        if let Some(boost_path) = first.vector.boosted_by.as_deref() {
            let values = source_values(document, boost_path);
            let value = if let [value] = values.as_slice() { *value } else { &Value::Null };
            let value = value.as_array().filter(|list| list.len() == 1).map_or(value, |list| &list[0]);
            let factor = value.as_f64().or_else(|| value.as_str().and_then(|number| number.parse::<f64>().ok()))
                .filter(|number| number.is_finite() && *number > 0.0).ok_or_else(|| {
                    SemanticError::Configuration(format!("Boost field '{boost_path}' must contain one positive number."))
                })?;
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
        put_path(document, &format!("_embeddings.{}.{}", first.field.path, first.name), stored);
    }
    Ok(documents)
}

fn populate_combo(document: &mut Value, path: &str, sources: &[String], partial: bool) {
    let (parent, leaf) = path.rsplit_once('.').unwrap_or(("", path));
    let prefix = if parent.is_empty() { String::new() } else { format!("{parent}.") };
    let sources: Vec<_> = sources.iter().map(|source| source.strip_prefix(&prefix).unwrap_or(source)).collect();
    write_combo(document, parent, leaf, &sources, partial);
}

fn write_combo(node: &mut Value, parent: &str, leaf: &str, sources: &[&str], partial: bool) {
    if let Some(items) = node.as_array_mut() {
        for item in items {
            write_combo(item, parent, leaf, sources, false);
        }
        return;
    }
    let Some(object) = node.as_object_mut() else { return };
    if parent.is_empty() {
        let text = combo_text(&Value::Object(object.clone()), sources);
        set_combo(object, leaf, text, partial);
        return;
    }

    let keys: Vec<_> = std::iter::once(parent).chain(parent.rmatch_indices('.').map(|(offset, _)| &parent[..offset]))
        .filter(|candidate| object.contains_key(*candidate)).collect();
    for key in keys {
        let remaining = parent.get(key.len() + 1..).unwrap_or("");
        write_combo(&mut object[key], remaining, leaf, sources, partial);
    }

    let prefix = format!("{parent}.");
    let siblings: serde_json::Map<String, Value> = object.iter().filter_map(|(path, value)| {
        path.strip_prefix(&prefix).map(|name| (name.to_owned(), value.clone()))
    }).collect();
    if !siblings.is_empty() {
        let text = combo_text(&Value::Object(siblings), sources);
        set_combo(object, &format!("{prefix}{leaf}"), text, partial);
    }
}

fn combo_text(node: &Value, sources: &[&str]) -> (String, bool) {
    let mut parts = Vec::new();
    let mut all_present = !sources.is_empty();
    for source in sources {
        let values = source_values(node, source);
        all_present &= !values.is_empty();
        for value in values {
            combo_parts(value, &mut parts);
        }
    }
    parts.retain(|part| !part.is_empty());
    (parts.join(" "), all_present)
}

fn set_combo(object: &mut serde_json::Map<String, Value>, leaf: &str, (text, all_present): (String, bool), partial: bool) {
    if !text.is_empty() {
        object.insert(leaf.to_owned(), json!(text));
    } else if partial && all_present {
        object.insert(leaf.to_owned(), Value::Null);
    } else {
        object.remove(leaf);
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
    let values: Vec<_> = vector.as_array().into_iter().flatten().filter_map(Value::as_f64).collect();
    *vector = json!(scale(&values, factor));
}

fn put_path(root: &mut Value, path: &str, value: Value) {
    if !root.is_object() {
        *root = json!({});
    }
    let key = std::iter::once(path).chain(path.rmatch_indices('.').map(|(offset, _)| &path[..offset]))
        .find(|key| root.get(*key).is_some())
        .unwrap_or_else(|| path.split_once('.').map_or(path, |(first, _)| first));
    if key == path {
        root[key] = value;
    } else {
        put_path(&mut root[key], &path[key.len() + 1..], value);
    }
}
