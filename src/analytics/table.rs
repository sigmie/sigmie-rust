use serde_json::{Value, json};

use super::{aggregation_name, window};
use crate::engine::SourceFilter;
use crate::search::{Properties, aggregation::Aggregation, parse_sort};

pub struct Table<'a> {
    pub name: &'a str,
    pub date_field: &'a str,
    pub from: &'a str,
    pub to: &'a str,
    pub limit: usize,
    pub source: SourceFilter,
    pub sort: Option<&'a str>,
}

impl Table<'_> {
    pub fn aggregation(&self, properties: &Properties) -> Result<Value, String> {
        let sort = self
            .sort
            .map(|sort| Self::sort_clause(sort.trim(), properties))
            .transpose()?;
        let hits = Aggregation::top_hits(self.limit, sort, self.source.raw());
        Ok(window(
            self.name,
            self.date_field,
            self.from,
            self.to,
            json!({"hits": hits.to_raw()}),
        ))
    }

    fn sort_clause(sort: &str, properties: &Properties) -> Result<Vec<Value>, String> {
        let mut bracket = false;
        let compact: String = sort
            .chars()
            .filter(|&c| {
                if c == '[' {
                    bracket = true;
                } else if c == ']' {
                    bracket = false;
                }
                !bracket || !c.is_whitespace()
            })
            .collect();
        let sort = compact.trim();
        if sort.is_empty() || sort.contains(char::is_whitespace) {
            return Err("Table sort must contain exactly one field.".into());
        }
        let (field, direction) = sort.split_once(':').unwrap_or((sort, "desc"));
        let parsed = if matches!(field, "_score" | "_doc") || field.contains('[') {
            parse_sort(properties, sort)
        } else if properties.resolve(field).is_none() {
            if field.is_empty() {
                return Err(format!("Invalid sort '{sort}'."));
            }
            if !matches!(direction, "asc" | "desc") {
                return Err(format!(
                    "Invalid direction '{direction}' for field '{field}'. Use 'asc' or 'desc'."
                ));
            }
            return Ok(vec![json!({field: {"order": direction}})]);
        } else {
            parse_sort(properties, &format!("{field}:{direction}"))
        };
        match parsed.strict()? {
            Value::Array(clauses) => Ok(clauses),
            _ => Err("Expected sort clauses.".into()),
        }
    }

    pub fn extract(&self, aggregations: &Value) -> Value {
        let hits = &aggregations[aggregation_name(self.name)]["hits"]["hits"]["hits"];
        let rows: Vec<_> = hits
            .as_array()
            .into_iter()
            .flatten()
            .map(|hit| {
                let document = match &hit["_source"] {
                    Value::Object(object) => Value::Object(object.clone()),
                    Value::Array(values) => Value::Object(
                        values
                            .iter()
                            .enumerate()
                            .map(|(index, value)| (index.to_string(), value.clone()))
                            .collect(),
                    ),
                    _ => json!({}),
                };
                json!({"id": hit["_id"], "document": document})
            })
            .collect();
        json!({"type": "table", "rows": rows})
    }
}
