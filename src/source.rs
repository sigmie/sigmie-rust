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
