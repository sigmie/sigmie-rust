//! Compose retrieval context from ordered search hits.
use crate::engine::Hit;
use crate::php_json;
use crate::source::source_values;
use serde_json::{Map, Value};

pub struct ContextComposer<'a> {
    pub fields: &'a [&'a str],
    pub separator: &'a str,
}

impl Default for ContextComposer<'_> {
    fn default() -> Self {
        Self {
            fields: &[],
            separator: "\n\n",
        }
    }
}

impl ContextComposer<'_> {
    pub fn compose(&self, hits: &[Hit]) -> String {
        self.compose_with(hits, |hit| {
            let source = &hit.document.source;
            if self.fields.is_empty() {
                let fields = match source {
                    Value::Object(fields) => return php_json::encode_prompt(fields),
                    Value::Array(items) => items
                        .iter()
                        .cloned()
                        .enumerate()
                        .map(|(index, item)| (index.to_string(), item))
                        .collect(),
                    Value::Null => Map::new(),
                    value => Map::from_iter([("0".to_owned(), value.clone())]),
                };
                return php_json::encode_prompt(&fields);
            }

            let mut selected = Map::new();
            for field in self.fields {
                let values = source_values(source, field);
                let value = match values.as_slice() {
                    [] => continue,
                    [one] => (*one).clone(),
                    _ => Value::Array(values.into_iter().cloned().collect()),
                };
                selected.insert((*field).to_owned(), value);
            }
            php_json::encode_prompt(&selected)
        })
    }

    pub fn compose_with(&self, hits: &[Hit], format: impl FnMut(&Hit) -> String) -> String {
        hits.iter().map(format).collect::<Vec<_>>().join(self.separator)
    }
}
