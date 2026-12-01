//! JSON tools for a configured index. Tool arguments cannot change its access scope.
mod analytics;
mod metadata;

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::{
    SigmieIndex,
    engine::{Document, Error, SearchResponse},
    search::{Search, parse_filter},
};

type FacetFormatter<'a> = dyn Fn(&str, Value) -> Value + Send + Sync + 'a;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IndexTool {
    Search,
    Describe,
    GetDocuments,
    SampleDocuments,
    FilterValues,
    Analytics,
}

impl IndexTool {
    pub const ALL: [Self; 6] = [
        Self::Search,
        Self::FilterValues,
        Self::SampleDocuments,
        Self::GetDocuments,
        Self::Describe,
        Self::Analytics,
    ];

    fn operation(self) -> &'static str {
        match self {
            Self::Analytics => "analytics",
            Self::Search => "search_index",
            Self::Describe => "describe_index",
            Self::GetDocuments => "get_documents",
            Self::SampleDocuments => "sample_documents",
            Self::FilterValues => "discover_filter_values",
        }
    }
}

/// Register these tools using the same scope and field policy.
pub struct IndexTools<'a> {
    index: &'a SigmieIndex,
    scope: Option<Value>,
    default_fields: Vec<String>,
    private_fields: Vec<String>,
    field_descriptions: HashMap<String, String>,
    facet_formatter: Option<Box<FacetFormatter<'a>>>,
}

impl SigmieIndex {
    /// Configure and register the JSON tools for this index.
    pub fn tools(&self) -> IndexTools<'_> {
        IndexTools::new(self)
    }
}

impl<'a> IndexTools<'a> {
    pub fn new(index: &'a SigmieIndex) -> Self {
        Self {
            index,
            scope: None,
            default_fields: vec![],
            private_fields: vec!["_embeddings".into()],
            field_descriptions: HashMap::new(),
            facet_formatter: None,
        }
    }

    /// Parse the trusted filter separately from tool arguments.
    pub fn with_base_filters(mut self, filters: &str) -> Result<Self, Error> {
        self.scope = if filters.is_empty() {
            None
        } else {
            Some(
                parse_filter(self.index.properties(), filters)
                    .and_then(|parsed| parsed.strict())
                    .map_err(|error| {
                        Error::Validation(format!("Invalid index tool scope: {error}"))
                    })?,
            )
        };
        Ok(self)
    }

    pub fn with_default_fields(
        mut self,
        fields: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.default_fields = fields.into_iter().map(Into::into).collect();
        self
    }

    /// Withhold these literal field paths and their descendants.
    pub fn with_private_fields(
        mut self,
        fields: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.private_fields
            .extend(fields.into_iter().map(Into::into));
        self
    }

    pub fn with_field_description(
        mut self,
        path: impl Into<String>,
        description: impl Into<String>,
    ) -> Self {
        self.field_descriptions
            .insert(path.into(), description.into());
        self
    }

    /// Customize decoded facet values for public fields.
    pub fn with_facet_formatter(
        mut self,
        formatter: impl Fn(&str, Value) -> Value + Send + Sync + 'a,
    ) -> Self {
        self.facet_formatter = Some(Box::new(formatter));
        self
    }

    pub fn name(&self, tool: IndexTool) -> String {
        let index = self.index.name();
        let operation = tool.operation();
        let name = format!("{operation}_{index}");
        if name.len() <= 64
            && name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
        {
            return name;
        }
        let hash = ring::digest::digest(&ring::digest::SHA256, index.as_bytes());
        let hash = hash.as_ref()[..16]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        format!("{operation}_{hash}")
    }

    /// Produce JSON arguments, results, and errors without binding to an agent runtime.
    pub async fn result(&self, tool: IndexTool, args: &Value) -> Result<Value, Error> {
        if !args.is_object() {
            return Err(Error::InvalidInput("tool arguments must be a JSON object"));
        }
        match tool {
            IndexTool::Analytics => self.analytics_result(args).await,
            IndexTool::Search => self.search(args).await,
            IndexTool::Describe => Ok(self.describe()),
            IndexTool::GetDocuments => self.get(args).await,
            IndexTool::SampleDocuments => self.sample(args).await,
            IndexTool::FilterValues => self.filter_values(args).await,
        }
    }

    /// Return actionable argument errors without exposing engine request details.
    pub async fn handle(&self, tool: IndexTool, args: &Value) -> Value {
        match self.result(tool, args).await {
            Ok(mut value) => {
                if tool == IndexTool::FilterValues
                    && let Some(values) = value.get_mut("values")
                    && let Some(items) = values.as_array_mut().filter(|items| !items.is_empty())
                {
                    *values = Value::Object(
                        std::mem::take(items)
                            .into_iter()
                            .enumerate()
                            .map(|(index, item)| (index.to_string(), item))
                            .collect(),
                    );
                }
                value
            }
            Err(error) => {
                let reason = match &error {
                    Error::Engine(error) if error.payload["timed_out"] == true => {
                        "Elasticsearch timed out before completing the search.".into()
                    }
                    Error::Engine(error)
                        if self.scope.is_none()
                            && self
                                .private_fields
                                .iter()
                                .all(|field| field == "_embeddings") =>
                    {
                        error
                            .reason
                            .as_deref()
                            .or_else(|| error.payload["error"].as_str())
                            .map(|reason| {
                                reason.split("at [Source:").next().unwrap_or(reason).trim()
                            })
                            .filter(|reason| !reason.is_empty())
                            .unwrap_or("Elasticsearch could not complete the search.")
                            .into()
                    }
                    Error::Engine(_) | Error::Transport(_) | Error::NoLiveNodes => {
                        "Elasticsearch could not complete the search.".into()
                    }
                    _ => error.to_string(),
                };
                json!({"error": format!("{reason} Check the field names and the filter/sort syntax in this tool's description, then try again.")})
            }
        }
    }

    fn is_private(&self, path: &str) -> bool {
        self.private_fields.iter().any(|field| {
            path == field
                || path
                    .strip_prefix(field)
                    .is_some_and(|suffix| suffix.starts_with('.'))
        })
    }

    fn ensure_public(&self, path: &str) -> Result<(), Error> {
        if self.is_private(path) {
            return Err(Error::Validation(format!(
                "Field {path} is private and cannot be listed, grouped, faceted or sorted; you can still filter on it."
            )));
        }
        Ok(())
    }

    fn output_fields(&self, args: &Value) -> Vec<String> {
        let fields = args["fields"]
            .as_str()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|field| !field.is_empty())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        if !fields.is_empty() {
            fields
        } else if !self.default_fields.is_empty() {
            self.default_fields.clone()
        } else {
            vec!["*".into()]
        }
    }

    fn scoped_search(&self, args: &Value) -> Search<'_> {
        let mut search = self.index.search();
        search.engine = self.index.client().engine();
        search.filter_clauses.extend(self.scope.clone());
        search.retrieve = Some(self.output_fields(args));
        search.except = self.private_fields.clone();
        search.fields = Some(
            search
                .properties
                .fields()
                .into_iter()
                .filter_map(|(path, _)| (!self.is_private(&path)).then_some(path))
                .collect(),
        );
        search
    }

    async fn search(&self, args: &Value) -> Result<Value, Error> {
        let mut search = self.scoped_search(args);
        search.query(&text(&args["query"]));
        search.filters = text(&args["filters"]);
        search.facets = text(&args["facets"]);
        search.selection = text(&args["facet_filters"]);
        search.sort = text(&args["sort"]);
        for expression in [&search.sort, &search.facets] {
            for token in expression.split_whitespace() {
                let field = token.split([':', '[']).next().unwrap_or_default();
                self.ensure_public(field)?;
                if let Some((geo_field, _)) = token.split_once('[') {
                    self.ensure_public(geo_field.rsplit(':').next().unwrap_or_default())?;
                }
            }
        }
        let page = integer(&args["page"], 1).clamp(1, i32::MAX.into());
        let per_page = integer(&args["per_page"], 10).clamp(0, i32::MAX.into());
        let from = (page - 1) * per_page;
        if from > i64::from(i32::MAX) {
            return Err(Error::Validation(
                "Page offset exceeds the maximum supported search offset.".into(),
            ));
        }
        search.offset(from as usize).size = per_page as usize;
        for token in text(&args["matches"])
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|token| !token.is_empty())
        {
            let (path, size) = token.split_once(':').unwrap_or((token, "100"));
            let valid =
                metadata::valid_path(path) && size.bytes().all(|byte| byte.is_ascii_digit());
            let size = size
                .parse::<usize>()
                .ok()
                .filter(|size| (1..=100).contains(size));
            let (true, Some(size)) = (valid, size) else {
                return Err(Error::Validation(format!(
                    "Invalid matches entry '{token}'. Use a nested path, optionally with ':size' from 1 to 100, e.g. 'sections.text:5'."
                )));
            };
            self.ensure_public(path)?;
            search
                .inner_hits
                .request(search.properties, &[path], size)
                .map_err(Error::Validation)?;
        }
        let (_, mut formatted) = self.run_search(&search).await?;
        let hits: Vec<_> = formatted["hits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|hit| {
                let mut source = self.clean_source(hit["_source"].clone(), "");
                source["_id"] = hit["_id"].clone();
                source
                    .as_object_mut()
                    .expect("source is an object")
                    .remove("_matches");
                if let Some(matches) = hit["_matches"].as_object() {
                    let matches = matches
                        .iter()
                        .map(|(path, group)| {
                            let mut group = group.clone();
                            if let Some(items) = group["items"].as_array_mut() {
                                for item in items {
                                    *item = self.clean_source(item.take(), path);
                                }
                            }
                            (path.clone(), group)
                        })
                        .collect();
                    source["_matches"] = Value::Object(matches);
                }
                source
            })
            .collect();
        let mut result = json!({"total":formatted["total"], "hits":hits});
        if !search.facets.is_empty() {
            let mut facets = formatted["facets"].take();
            if let Some(fields) = facets.as_object_mut() {
                fields.retain(|field, values| {
                    if self.is_private(field) {
                        return false;
                    }
                    *values = self.format_facet(field, values.take());
                    true
                });
            }
            result["facets"] = facets;
        }
        Ok(result)
    }

    async fn get(&self, args: &Value) -> Result<Value, Error> {
        let ids = args["ids"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| {
                if let Some(id) = value.as_str().filter(|id| !id.is_empty()) {
                    return Some(id.to_owned());
                }
                value
                    .as_i64()
                    .map(|id| id.to_string())
                    .or_else(|| value.as_u64().map(|id| id.to_string()))
            })
            .take(100);
        let mut positions = HashMap::new();
        let mut ids_in_order = Vec::new();
        for id in ids {
            positions.entry(id.clone()).or_insert_with(|| {
                ids_in_order.push(id);
                ids_in_order.len() - 1
            });
        }
        if ids_in_order.is_empty() {
            return Ok(json!([]));
        }
        let mut search = self.scoped_search(args);
        search.query("");
        search.size = ids_in_order.len();
        search
            .filter_clauses
            .push(json!({"ids":{"values":ids_in_order}}));
        let (_, mut formatted) = self.run_search(&search).await?;
        let mut hits = formatted["hits"]
            .take()
            .as_array_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        hits.retain(|hit| {
            hit["_id"]
                .as_str()
                .is_some_and(|id| positions.contains_key(id))
        });
        hits.sort_by_key(|hit| {
            hit["_id"]
                .as_str()
                .and_then(|id| positions.get(id))
                .copied()
        });
        Ok(Value::Array(hits.into_iter().map(|hit| {
            json!({"_id":hit["_id"], "_source":self.clean_source(hit["_source"].clone(), "")})
        }).collect()))
    }

    async fn sample(&self, args: &Value) -> Result<Value, Error> {
        let limit = integer(&args["limit"], 5).clamp(1, 20) as usize;
        let mut collection = self
            .index
            .client()
            .collection(self.index.name())
            .only(self.output_fields(args))
            .except(self.private_fields.clone());
        if let Some(scope) = &self.scope {
            collection = collection.filter_query(scope.clone())?;
        }
        let rows = collection.random(limit).await?.into_iter().map(|Document { id, source, .. }| {
            json!({"_id":id, "_source":self.clean_source(source, "")})
        }).collect();
        Ok(Value::Array(rows))
    }

    async fn filter_values(&self, args: &Value) -> Result<Value, Error> {
        let field = args["field"].as_str().unwrap_or("").trim();
        self.ensure_public(field)?;
        let mapped = self
            .index
            .properties()
            .resolve(field)
            .filter(|_| metadata::valid_path(field))
            .ok_or_else(|| Error::Validation(format!("Field {field} does not exist.")))?
            .0;
        let limit = integer(&args["limit"], 20).clamp(0, i32::MAX.into());
        let mut search = self.scoped_search(args);
        search.query("");
        search.size = 0;
        search.filters = text(&args["filters"]);
        search.facets = if mapped.kind() == "price" {
            field.into()
        } else {
            format!("{field}:{}", limit.max(1))
        };
        let request = search.make_search().map_err(Error::Validation)?;
        if limit == 0 {
            return Ok(json!({"field":field, "values":[], "truncated":false, "other_documents":0}));
        }
        let (raw, mut formatted) = self.execute(&search, &request).await?;
        let other = omitted_buckets(&raw.raw()["aggregations"][field], field);
        Ok(json!({
            "field":field, "values":self.format_facet(field, formatted["facets"][field].take()),
            "truncated":other > 0, "other_documents":other,
        }))
    }

    fn format_facet(&self, field: &str, values: Value) -> Value {
        match &self.facet_formatter {
            Some(formatter) => formatter(field, values),
            None => values,
        }
    }

    async fn run_search(&self, search: &Search<'_>) -> Result<(SearchResponse, Value), Error> {
        let request = search.make_search().map_err(Error::Validation)?;
        self.execute(search, &request).await
    }

    async fn execute(
        &self,
        search: &Search<'_>,
        request: &Value,
    ) -> Result<(SearchResponse, Value), Error> {
        let response = self
            .index
            .client()
            .search(self.index.name(), request)
            .await?;
        let formatted = search
            .format_response(response.raw(), None, response.status())
            .map_err(Error::Validation)?;
        Ok((response, formatted))
    }

    fn clean_source(&self, mut source: Value, path: &str) -> Value {
        if !source.is_object() {
            return json!({});
        }
        sanitize(self, &mut source, path);
        source
    }
}

fn sanitize(tools: &IndexTools<'_>, value: &mut Value, path: &str) {
    match value {
        Value::Array(values) => values
            .iter_mut()
            .for_each(|value| sanitize(tools, value, path)),
        Value::Object(fields) => fields.retain(|name, value| {
            let path = if path.is_empty() {
                name.clone()
            } else {
                format!("{path}.{name}")
            };
            if tools.is_private(&path) || name == "_embeddings" {
                return false;
            }
            sanitize(tools, value, &path);
            true
        }),
        _ => {}
    }
}

fn omitted_buckets(mut node: &Value, field: &str) -> u64 {
    while let Some(nested) = node.get("_nested") {
        node = nested;
    }
    loop {
        if let Some(count) = node["sum_other_doc_count"].as_u64() {
            return count;
        }
        let Some(child) = node.get(field) else {
            return 0;
        };
        node = child;
    }
}

fn text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Number(value) => value.to_string(),
        Value::Bool(true) => "1".into(),
        _ => String::new(),
    }
}

fn integer(value: &Value, default: i64) -> i64 {
    value
        .as_i64()
        .or_else(|| {
            value
                .as_u64()
                .map(|value| i64::try_from(value).unwrap_or(i64::MAX))
        })
        .or_else(|| value.as_f64().map(|value| value as i64))
        .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
        .unwrap_or(default)
}
