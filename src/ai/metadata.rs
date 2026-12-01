use serde_json::{Value, json};

use super::{IndexTool, IndexTools};
use crate::search::{Field, Properties, parse_facets};

const MAX_INTEGER: i64 = i32::MAX as i64;

impl IndexTools<'_> {
    /// JSON Schema for all arguments, including nullable keys for strict function calling.
    pub fn schema(&self, tool: IndexTool) -> Value {
        let fields = || {
            string(
                true,
                &format!(
                    "Comma-separated source fields to return, including dotted paths. Pass null for the default: {}.",
                    if self.default_fields.is_empty() {
                        "all fields".into()
                    } else {
                        self.default_fields.join(",")
                    },
                ),
            )
        };
        let filter = || string(true, "Filter expression. Pass null for no filters.");
        let properties = match tool {
            IndexTool::Analytics => self.analytics_properties(),
            IndexTool::Search => json!({
                "query": string(false, "Search query text"),
                "filters": filter(),
                "sort": string(true, "Sort expression. Pass null for relevance."),
                "facets": string(true, "Space-separated facet fields. Pass null for no facets."),
                "facet_filters": string(true, "Active facet filter values. Pass null for no selections."),
                "per_page": integer(0, MAX_INTEGER, 10, "Number of results per page"),
                "page": integer(1, MAX_INTEGER, 1, "Page number"),
                "fields": fields(),
                "matches": string(true, "Nested paths with optional :size from 1 to 100. Pass null for none."),
            }),
            IndexTool::Describe => json!({}),
            IndexTool::GetDocuments => json!({
                "ids": {"type":"array", "minItems":1, "maxItems":100, "items":{"type":"string","minLength":1}, "description":"Document IDs to retrieve"},
                "fields": fields(),
            }),
            IndexTool::SampleDocuments => json!({
                "limit": integer(1, 20, 5, "Number of example documents to return"),
                "fields": fields(),
            }),
            IndexTool::FilterValues => json!({
                "field": string(false, "Facetable field to list values for"),
                "filters": filter(),
                "limit": integer(0, MAX_INTEGER, 20, "Maximum number of values to return"),
            }),
        };
        let required = properties.as_object().unwrap().keys().collect::<Vec<_>>();
        json!({"type":"object", "properties":properties, "required":required, "additionalProperties":false})
    }

    pub fn definition(&self, tool: IndexTool) -> Value {
        json!({
            "name": self.name(tool),
            "description": self.description(tool),
            "parameters": self.schema(tool),
        })
    }

    pub fn definitions(&self) -> impl Iterator<Item = Value> + '_ {
        IndexTool::ALL.into_iter().map(|tool| self.definition(tool))
    }

    pub fn description(&self, tool: IndexTool) -> String {
        let index = self.index.name();
        let discover = self.name(IndexTool::FilterValues);
        match tool {
            IndexTool::Analytics => self.analytics_description(),
            IndexTool::Search => {
                let mut lines = Vec::new();
                field_lines(
                    &self.fields(self.index.properties(), "", ""),
                    "",
                    &mut lines,
                );
                let mut description = format!("Search the '{index}' index.");
                if !lines.is_empty() {
                    description += &format!("\n\nAvailable fields:\n{}", lines.join("\n"));
                }
                let syntax = filter_syntax();
                let describe = self.name(IndexTool::Describe);
                description += &format!(
                    "\n\nFilter operators: AND, OR, AND NOT\nNegation: NOT field:'value'\nGrouping: (field:'a' OR field:'b') AND other>10\nExists check: field:*\nSort: {}\nGeo sort: field[lat,lon]:km:asc\nFacets: {}\nMatching: {}\nOutput: each hit holds `_id` and the selected source fields.\nMatches: list nested paths in `matches` (e.g. 'sections.text:5'). Items return in `_matches` with `total`, `items`, and `_offset` per item.\nDiscovering valid values: call {discover} with the field name and optional `filters` before filtering.\nSchema: call {describe} for field types and capabilities.",
                    syntax["sort"].as_str().unwrap(),
                    syntax["facets"].as_str().unwrap(),
                    matching_note(&discover)
                );
                description
            }
            IndexTool::Describe => format!(
                "Return the queryable schema of the '{index}' index with field types, capabilities, examples, and filter, sort, and facet syntax."
            ),
            IndexTool::GetDocuments => {
                let search = self.name(IndexTool::Search);
                let sample = self.name(IndexTool::SampleDocuments);
                format!(
                    "Retrieve documents from the '{index}' index by `_id`. Pass IDs from {search} or {sample}. Missing IDs are omitted."
                )
            }
            IndexTool::SampleDocuments => format!(
                "Return random example documents from the '{index}' index to show available values and data shape."
            ),
            IndexTool::FilterValues => {
                let mut description = format!(
                    "List valid values of a facetable field in the '{index}' index. Provide a `field` and optional `filters`. Terms return value counts. Numeric and date fields return bounds. A truncated result omits `other_documents` documents; increase `limit` or narrow the filter."
                );
                let fields = self
                    .private_fields
                    .iter()
                    .filter(|field| field.as_str() != "_embeddings")
                    .cloned()
                    .collect::<Vec<_>>();
                if !fields.is_empty() {
                    description +=
                        &format!("\n\nPrivate fields (filter only): {}.", fields.join(", "));
                }
                description
            }
        }
    }

    pub(super) fn describe(&self) -> Value {
        let discover = self.name(IndexTool::FilterValues);
        let sample = self.name(IndexTool::SampleDocuments);
        json!({
            "index":self.index.name(),
            "fields":self.fields(self.index.properties(), "", ""),
            "filter_syntax":filter_syntax(),
            "notes":[matching_note(&discover), format!("Use {discover} to list a field's valid values; use {sample} to see example records.")],
        })
    }

    fn fields(&self, properties: &Properties, prefix: &str, parent: &str) -> Vec<Value> {
        let mut fields = Vec::new();
        for field in &properties.0 {
            let name = join(prefix, &field.name);
            let path = join(parent, &name);
            if field.ty() == "object" {
                if field.mapping["enabled"] != false && path != "_embeddings" {
                    fields.extend(self.fields(&field.children, &name, parent));
                }
                continue;
            }
            let Some(kind) = field_type(field) else {
                continue;
            };
            let private = self.is_private(&path);
            let mut schema = json!({
                "name":name, "type":kind, "sortable": !private && !path.contains(|c: char| c == ':' || c.is_whitespace())
                    && (field.ty() == "geo_point" || field.sort_name(&path).is_some()),
                "facetable": !private && valid_path(&path) && parse_facets(self.index.properties(), &path, "")
                    .is_ok_and(|facets| facets.errors.is_empty() && facets.fields == [path.as_str()]),
            });
            if private {
                schema["filter_only"] = json!(true);
            }
            if let Some(description) = self.field_descriptions.get(&path) {
                schema["description"] = json!(description);
            }
            let filter = if field.ty() == "nested" {
                let children = self.fields(&field.children, "", &path);
                let clauses: Vec<_> = children
                    .iter()
                    .filter_map(|child| {
                        let example = child["filter"].as_str()?;
                        if !child["filterable"].as_bool().unwrap_or(false) {
                            return None;
                        }
                        Some(if child["type"] == "nested" {
                            example
                        } else {
                            example.split_whitespace().next().unwrap_or_default()
                        })
                    })
                    .collect();
                let filter = if !valid_path(&path) {
                    "query only".into()
                } else if clauses.is_empty() {
                    format!("{name}:*")
                } else {
                    format!("{name}:{{{}}}", clauses.join(" AND "))
                };
                schema["subfields"] = json!(children);
                filter
            } else {
                filter_example(field, &name, &path, kind)
            };
            schema["filterable"] = json!(!filter.is_empty() && filter != "query only");
            schema["filter"] = json!(filter);
            fields.push(schema);
        }
        fields
    }
}

fn string(nullable: bool, description: &str) -> Value {
    let kind = if nullable {
        json!(["string", "null"])
    } else {
        json!("string")
    };
    json!({"type":kind, "description":description})
}

fn integer(min: i64, max: i64, default: i64, description: &str) -> Value {
    json!({"type":["integer","null"], "description":description, "minimum":min, "maximum":max, "default":default})
}

fn join(prefix: &str, child: &str) -> String {
    if prefix.is_empty() {
        child.into()
    } else {
        format!("{prefix}.{child}")
    }
}

pub(super) fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '_' | '@' | '.' | '-')
                || !c.is_ascii() && !c.is_whitespace()
        })
}

fn filter_syntax() -> Value {
    json!({
        "operators":"AND, OR, AND NOT",
        "negation":"NOT field:'value'",
        "grouping":"(field:'a' OR field:'b') AND other>10",
        "exists":"field:*",
        "sort":"space-separated 'field:asc' or 'field:desc' — direction after a COLON (e.g. 'price:asc name:desc'), plus '_score'. 'price asc' (a space) is INVALID.",
        "geo_sort":"field[lat,lon]:km:asc",
        "facets":"field1 field2:20 (space-separated; :size for term fields, :interval for price; number, date, and datetime take no parameter)",
    })
}

fn matching_note(discover: &str) -> String {
    format!(
        "Equality on keyword() is case-insensitive because its normalizer lowercases. Equality on a text field's keyword subfield and on caseSensitiveKeyword() is case-sensitive. If a filter returns 0 unexpectedly, call {discover} on that field to confirm the exact stored values (including casing)."
    )
}

fn field_lines(fields: &[Value], indent: &str, lines: &mut Vec<String>) {
    for field in fields {
        let mut capabilities = Vec::new();
        if field["filter_only"] == true {
            capabilities.push("filter only");
        } else {
            for capability in ["sortable", "facetable"] {
                if field[capability] == true {
                    capabilities.push(capability);
                }
            }
        }
        let tags = if capabilities.is_empty() {
            String::new()
        } else {
            format!(" ({})", capabilities.join(", "))
        };
        let name = field["name"].as_str().unwrap_or("");
        let ty = field["type"].as_str().unwrap_or("");
        let filter = field["filter"].as_str().unwrap_or("");
        let description = field["description"]
            .as_str()
            .map_or_else(String::new, |value| format!(" — {value}"));
        lines.push(format!(
            "{indent}- {name} [{ty}]{tags}: {filter}{description}"
        ));
        if let Some(children) = field["subfields"]
            .as_array()
            .filter(|children| !children.is_empty())
        {
            lines.push(format!("{indent}  Sub-fields:"));
            field_lines(children, &format!("{indent}  "), lines);
        }
    }
}

fn field_type(field: &Field) -> Option<&'static str> {
    Some(match field.ty() {
        "keyword" | "constant_keyword" => "keyword",
        "integer" | "long" | "unsigned_long" | "short" | "byte" | "float" | "double"
        | "half_float" | "scaled_float" => "number",
        "boolean" => "boolean",
        "date" | "date_nanos" => "date",
        "geo_point" => "geo",
        "flattened" | "flat_object" => "flat_object",
        "nested" => "nested",
        "text" | "match_only_text" | "search_as_you_type" => "text",
        ty if ty.ends_with("_range") => "range",
        _ => return None,
    })
}

fn filter_example(field: &Field, name: &str, path: &str, kind: &str) -> String {
    if !valid_path(path) {
        return "query only".into();
    }
    if field.exact_name(path).is_none() {
        return if kind == "text" {
            "query only".into()
        } else {
            String::new()
        };
    }
    if field.kind() == "identifier" {
        return format!("{name}:42 {name}:[1,2] {name}>10");
    }
    match kind {
        "keyword" => format!("{name}:'value' {name}:['a','b'] {name}:val*"),
        "text" => format!("{name}:'value' {name}:['a','b']"),
        "number" => format!("{name}>n {name}<=n {name}:min..max"),
        "boolean" => format!("{name}:true {name}:false"),
        "geo" => format!("{name}:10km[lat,lon]"),
        "flat_object" => format!("{name}:'value'"),
        "date" => {
            let format = field.mapping["format"]
                .as_str()
                .unwrap_or("")
                .split("||")
                .next()
                .unwrap_or("");
            let (start, end) = date_examples(format);
            format!("{name}>'{start}' {name}<'{end}'")
        }
        "range" => match field.ty() {
            "date_range" => format!("{name}>'2024-01-01'"),
            "ip_range" => format!("{name}:'192.0.2.1'"),
            _ => format!("{name}>n {name}:min..max"),
        },
        _ => String::new(),
    }
}

fn date_examples(format: &str) -> (&'static str, &'static str) {
    match format {
        "epoch_second" => ("1704067200", "1735603200"),
        "epoch_millis" => ("1704067200000", "1735603200000"),
        "dd/MM/yyyy" | "dd/MM/uuuu" => ("01/01/2024", "31/12/2024"),
        "MM/dd/yyyy" => ("01/01/2024", "12/31/2024"),
        "yyyy/MM/dd" => ("2024/01/01", "2024/12/31"),
        "yyyy" | "uuuu" | "strict_year" => ("2024", "2025"),
        _ => ("2024-01-01", "2024-12-31"),
    }
}
