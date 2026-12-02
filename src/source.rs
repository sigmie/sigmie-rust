use crate::search::Properties;
use serde_json::Value;

fn child<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
    if node.is_array() {
        let index = key.parse::<usize>().ok()?;
        return (index.to_string() == key).then(|| node.get(index)).flatten();
    }
    node.get(key)
}

pub(crate) fn source_values<'a>(node: &'a Value, path: &str) -> Vec<&'a Value> {
    if let Some(items) = node.as_array() {
        let values: Vec<_> = items.iter().flat_map(|item| source_values(item, path)).collect();
        if !values.is_empty() {
            return values;
        }
    }

    if let Some(value) = child(node, path) {
        return vec![value];
    }

    for (offset, _) in path.rmatch_indices('.') {
        if let Some(child) = child(node, &path[..offset]) {
            let values = source_values(child, &path[offset + 1..]);
            if !values.is_empty() {
                return values;
            }
        }
    }
    Vec::new()
}

// Document writes visit both a literal dotted key and nested representations.
// A replaced list or null parent explicitly clears omitted descendants.
pub(crate) fn document_values<'a>(node: &'a Value, path: &str, properties: Option<&Properties>) -> Vec<&'a Value> {
    if node.is_null() {
        return vec![&Value::Null];
    }
    if let Some(items) = node.as_array() {
        let values: Vec<_> = items
            .iter()
            .flat_map(|item| document_values(item, path, properties))
            .collect();
        return if values.is_empty() { vec![&Value::Null] } else { values };
    }
    let mut values = Vec::new();
    for key in std::iter::once(path).chain(path.rmatch_indices('.').map(|(offset, _)| &path[..offset])) {
        let Some(value) = node.get(key) else { continue };
        if key == path {
            values.push(value);
        } else {
            let container = properties.and_then(|p| p.0.iter().find(|f| f.name == key));
            if container.is_some_and(|field| field.mapping_options()["enabled"] == false) {
                continue;
            }
            values.extend(document_values(
                value,
                &path[key.len() + 1..],
                container.map(|f| &f.children),
            ));
        }
    }
    values
}
