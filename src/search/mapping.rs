use serde_json::{Value, json};

use super::analysis::Analysis;

mod envelope;
mod vectors;
pub use envelope::Mappings;

type QueryFactory = dyn Fn(&Field, &str, &str) -> Vec<Value> + Send + Sync;
#[derive(Clone)]
struct CustomQueries(std::sync::Arc<QueryFactory>);
impl std::fmt::Debug for CustomQueries {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("custom field queries")
    }
}

/// Mapping data keeps field declaration order for search clauses and source selection.
#[derive(Clone, Debug)]
pub struct Field {
    pub name: String,
    mapping: Value,
    pub children: Properties,
    explicit_properties: bool,
    pub disjunctive: bool,
    queries: Option<CustomQueries>,
    pub(crate) facet_aggregation: Option<fn(&str, &str) -> Result<Value, String>>,
    filter_subfield: Option<String>,
    analyzer: Option<Box<Analysis>>,
    normalizer: Option<Box<Analysis>>,
    subfields: Option<Properties>,
    restored_search_analyzer: Option<String>,
    combo_sources: Option<Vec<String>>,
    keyword_requested: bool,
}
impl Field {
    /// Create a field from an engine mapping and preserve its mapping options.
    #[must_use]
    pub fn raw(name: impl Into<String>, mut mapping: Value) -> Self {
        for key in ["fields", "properties", "meta"] {
            if let Some(entries) = mapping[key].as_array() {
                mapping[key] = Value::Object(
                    entries
                        .iter()
                        .cloned()
                        .enumerate()
                        .map(|(index, value)| (index.to_string(), value))
                        .collect(),
                );
            }
        }
        if mapping["method"]["parameters"].as_array().is_some_and(Vec::is_empty) {
            mapping["method"]["parameters"] = json!({});
        }
        if mapping["type"] == "date" && mapping.get("format").is_none() {
            mapping["format"] = json!("strict_date_optional_time||epoch_millis");
        }
        if let Some(prefixes) = mapping.get_mut("index_prefixes").and_then(Value::as_object_mut) {
            prefixes.entry("min_chars").or_insert(json!(2));
            prefixes.entry("max_chars").or_insert(json!(5));
        }
        let properties = mapping
            .as_object_mut()
            .and_then(|options| options.shift_remove("properties"));
        let children = properties.as_ref().map(Properties::from_raw).unwrap_or_default();
        let subfields = mapping
            .as_object_mut()
            .and_then(|options| options.shift_remove("fields"))
            .as_ref()
            .map(Properties::from_raw);
        Self {
            name: name.into(),
            mapping,
            children,
            explicit_properties: properties.is_some(),
            disjunctive: false,
            queries: None,
            facet_aggregation: None,
            filter_subfield: None,
            analyzer: None,
            normalizer: None,
            subfields,
            restored_search_analyzer: None,
            combo_sources: None,
            keyword_requested: false,
        }
    }
    /// Create a field by its Sigmie kind or engine type name.
    #[must_use]
    pub fn new(name: &str, kind: &str) -> Self {
        let kind = match kind {
            "longtext" => "long_text",
            "shorttext" => "short_text",
            "datetime" => "date_time",
            "html" => "h_t_m_l",
            "id" => "identifier",
            "range" => "integer_range",
            "bool" => "boolean",
            "number" => "integer",
            k => k,
        };
        let ty = match kind {
            "category" | "title" | "address" | "tags" | "path" | "long_text" | "short_text" | "email"
            | "searchable_number" | "name" | "h_t_m_l" | "image" | "combo" => "text",
            "flat_object" => "flattened",
            "identifier" | "case_sensitive_keyword" => "keyword",
            "date_time" => "date",
            "boost" => "float",
            "price" => "scaled_float",
            other => other,
        };
        let component = name.replace('%', "%25").replace('.', "%2E");
        let component = component
            .strip_prefix('_')
            .map_or_else(|| component.clone(), |rest| format!("%5F{rest}"));
        let mut f = Self::raw(name, json!({"type":ty,"meta":{"type":kind}}));
        match kind {
            "keyword" => f.mapping["normalizer"] = json!(format!("{component}_field_normalizer")),
            "date" | "date_time" => f.mapping["format"] = json!("strict_date_optional_time_nanos"),
            "category" | "title" | "searchable_number" | "address" | "email" | "name" => {
                f = f.with_keyword().sortable();
            }
            "tags" | "path" => f = f.with_keyword(),
            "identifier" => f = f.with_subfield(Self::new("sortable", "long")),
            _ => (),
        }
        if matches!(kind, "object" | "nested" | "completion") {
            f.mapping = json!({"type":ty});
        }
        if kind == "search_as_you_type" {
            f.mapping["meta"]["type"] = json!("text");
        }
        if matches!(
            kind,
            "title" | "address" | "tags" | "email" | "searchable_number" | "path" | "h_t_m_l"
        ) {
            f.mapping["analyzer"] = json!(format!("{component}_field_analyzer"));
        }
        if matches!(kind, "address" | "email" | "name" | "path") {
            f.mapping["index_prefixes"] = json!({"min_chars":1,"max_chars":10});
        }
        if kind == "name" {
            f = f.with_name_grams(4, 5);
        }
        if kind == "price" || kind == "scaled_float" {
            f.mapping["scaling_factor"] = json!(100);
        }
        f
    }

    /// Create an analyzed text field for full-text search.
    #[must_use]
    pub fn text(name: &str) -> Self {
        Self::new(name, "text")
    }

    /// Create an analyzed title field with keyword and sortable subfields.
    #[must_use]
    pub fn title(name: &str) -> Self {
        Self::new(name, "title")
    }

    /// Create a normalized keyword field for exact filters, facets, and sorting.
    #[must_use]
    pub fn keyword(name: &str) -> Self {
        Self::new(name, "keyword")
    }

    /// Create an exact keyword field that preserves case.
    #[must_use]
    pub fn case_sensitive_keyword(name: &str) -> Self {
        Self::new(name, "case_sensitive_keyword")
    }

    /// Create a boolean field.
    #[must_use]
    pub fn boolean(name: &str) -> Self {
        Self::new(name, "boolean")
    }

    /// Create a signed 32-bit integer field.
    #[must_use]
    pub fn integer(name: &str) -> Self {
        Self::new(name, "integer")
    }

    /// Create a signed 64-bit integer field.
    #[must_use]
    pub fn long(name: &str) -> Self {
        Self::new(name, "long")
    }

    /// Create a single-precision floating-point field.
    #[must_use]
    pub fn float(name: &str) -> Self {
        Self::new(name, "float")
    }

    /// Create a double-precision floating-point field.
    #[must_use]
    pub fn double(name: &str) -> Self {
        Self::new(name, "double")
    }

    /// Create a date field that accepts ISO 8601 timestamps.
    #[must_use]
    pub fn date(name: &str) -> Self {
        Self::new(name, "date")
    }

    /// Create an object field with the given child fields.
    #[must_use]
    pub fn object(name: &str, children: Properties) -> Self {
        Self::container(name, "object", children)
    }

    /// Create a nested field whose child objects are searched independently.
    #[must_use]
    pub fn nested(name: &str, children: Properties) -> Self {
        Self::container(name, "nested", children)
    }

    pub fn vector(name: &str, dimensions: usize) -> Self {
        Self::raw(
            name,
            json!({"type":"dense_vector","dims":dimensions,"index":true,"similarity":"cosine"}),
        )
    }

    pub fn nested_vector(name: &str, dimensions: usize) -> Self {
        Self::container(
            name,
            "nested",
            Properties::from_raw(&json!({
                "vector":{"type":"dense_vector","dims":dimensions,"index":false}
            })),
        )
    }

    pub fn vector_similarity(&self) -> Option<crate::semantic::Similarity> {
        matches!(self.ty(), "dense_vector" | "knn_vector").then(|| vectors::similarity(&self.mapping))
    }

    pub fn with_name_grams(mut self, min: u32, max: u32) -> Self {
        self.mapping["analyzer"] = json!(format!("name_ngram_field_analyzer_{min}_{max}"));
        let prefix = self.name_prefix_subfield();
        self.with_subfield(Field::raw(
            prefix,
            json!({
                "type":"text","meta":{"type":"text"},"analyzer":format!("name_text_field_analyzer_{min}")
            }),
        ))
    }

    pub fn combo(name: &str, sources: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut field = Self::raw(name, Value::Null);
        field.combo_sources = Some(sources.into_iter().map(Into::into).collect());
        field
    }

    pub(crate) fn semantic_kind(&self) -> crate::semantic::FieldKind {
        use crate::semantic::FieldKind;
        if let Some(sources) = self.combo_sources() {
            FieldKind::Combo(sources.to_vec())
        } else {
            match self.kind() {
                "image" => FieldKind::Image,
                "completion" => FieldKind::Completion,
                _ => FieldKind::Text,
            }
        }
    }

    pub fn combo_sources(&self) -> Option<&[String]> {
        self.combo_sources.as_deref()
    }

    pub fn with_scaling_factor(mut self, factor: f64) -> Self {
        self.mapping["scaling_factor"] = json!(factor);
        self
    }

    pub fn with_date_format(mut self, format: &str) -> Self {
        let current = self.mapping["format"].as_str().unwrap_or_default();
        self.mapping["format"] = if current.is_empty() {
            json!(format)
        } else {
            json!(format!("{current}||{format}"))
        };
        self
    }

    pub fn indexed_prefix_name(&self, path: &str) -> Option<String> {
        self.mapping["index_prefixes"]
            .is_object()
            .then(|| format!("{path}._index_prefix"))
    }

    pub fn with_copy_targets(mut self, targets: impl IntoIterator<Item = impl AsRef<str>>) -> Self {
        let targets: Vec<_> = targets.into_iter().map(|name| json!(name.as_ref())).collect();
        self.mapping["copy_to"] = json!(targets);
        self
    }

    pub fn with_copy_target(mut self, target: &str) -> Self {
        self.mapping["copy_to"] = json!(target);
        self
    }

    pub fn configure_children(
        &mut self,
        configure: impl FnOnce(&mut Properties) -> Result<(), String>,
    ) -> Result<&mut Self, String> {
        if !matches!(self.ty(), "object" | "nested") {
            return Err(format!("Field {} is not a container.", self.name));
        }
        let mut children = self.children.clone();
        configure(&mut children)?;
        self.children = children;
        Ok(self)
    }

    /// Native options for this field. Use `to_raw` to include child fields and multifields.
    pub fn mapping_options(&self) -> &Value {
        &self.mapping
    }

    /// Edit a native option. Use `configure_children` or `configure_subfields` to edit the schema.
    pub fn set_mapping_option(&mut self, key: &str, value: Value) -> Result<&mut Self, String> {
        if matches!(key, "fields" | "properties") {
            return Err(format!("Edit {key} through the typed schema."));
        }
        let mapping = self
            .mapping
            .as_object_mut()
            .ok_or_else(|| format!("Field {} has no mapping options.", self.name))?;
        mapping.insert(key.to_owned(), value);
        Ok(self)
    }

    pub fn with_metadata(mut self, metadata: serde_json::Map<String, Value>) -> Self {
        if !self.mapping["meta"].is_object() {
            self.mapping["meta"] = json!({});
        }
        self.mapping["meta"].as_object_mut().unwrap().extend(metadata);
        self
    }

    pub fn with_completion(mut self) -> Self {
        self.mapping = json!({"type":"completion"});
        self.analyzer = None;
        self.normalizer = None;
        self.children = Properties::default();
        self.explicit_properties = false;
        self.subfields = None;
        self.keyword_requested = false;
        self
    }
    pub fn with_facet_aggregation(mut self, factory: fn(&str, &str) -> Result<Value, String>) -> Self {
        self.facet_aggregation = Some(factory);
        self
    }

    pub fn with_filter_subfield(mut self, name: impl Into<String>) -> Self {
        self.filter_subfield = Some(name.into());
        self
    }

    pub(crate) fn filter_name(&self, path: &str) -> Option<String> {
        self.filter_subfield
            .as_ref()
            .map(|name| format!("{path}.{name}"))
            .or_else(|| self.exact_name(path))
    }

    pub fn with_queries(mut self, factory: impl Fn(&Field, &str, &str) -> Vec<Value> + Send + Sync + 'static) -> Self {
        self.queries = Some(CustomQueries(std::sync::Arc::new(factory)));
        self
    }

    pub fn with_analyzer(mut self, name: &str, definitions: Analysis) -> Self {
        self.mapping["analyzer"] = json!(name);
        self.analyzer = Some(Box::new(definitions));
        self
    }

    pub fn without_analyzer(mut self) -> Self {
        if let Some(mapping) = self.mapping.as_object_mut() {
            mapping.remove("analyzer");
        }
        self.analyzer = None;
        self
    }

    pub fn search_synonyms(mut self, enabled: bool) -> Self {
        if enabled {
            self.mapping["search_analyzer"] = json!("default_with_synonyms");
        } else if self.mapping["search_analyzer"] == "default_with_synonyms" {
            self.mapping.as_object_mut().unwrap().remove("search_analyzer");
        }
        self
    }

    pub(super) fn name_prefix_subfield(&self) -> String {
        format!("{}_text", self.name.rsplit('.').next().unwrap_or(&self.name))
    }

    pub fn with_normalizer(mut self, name: &str, definitions: Analysis) -> Self {
        self.mapping["normalizer"] = json!(name);
        self.normalizer = Some(Box::new(definitions));
        self
    }

    pub fn with_subfield(mut self, field: Field) -> Self {
        self.subfields.get_or_insert_with(Properties::default).insert(field);
        self
    }

    /// Return the declared multifields in declaration order.
    pub fn subfields(&self) -> &[Field] {
        self.subfields.as_ref().map_or(&[], |fields| fields.0.as_slice())
    }

    pub fn subfield(&self, name: &str) -> Option<&Field> {
        self.subfields().iter().find(|field| field.name == name)
    }

    /// Edit the multifields. A failed edit leaves the current schema intact.
    pub fn configure_subfields(
        &mut self,
        configure: impl FnOnce(&mut Properties) -> Result<(), String>,
    ) -> Result<&mut Self, String> {
        let mut subfields = self.subfields.clone().unwrap_or_default();
        configure(&mut subfields)?;
        self.subfields = Some(subfields);
        Ok(self)
    }

    pub(super) fn register_analysis(&self, analysis: &mut Analysis) -> Result<(), String> {
        if self.keyword_requested {
            self.check_keyword_mode()?;
        }
        for definitions in self.analyzer.iter().chain(&self.normalizer) {
            analysis.register_field_components(definitions)?;
        }
        for field in self.children.0.iter().chain(self.subfields()) {
            field.register_analysis(analysis)?;
        }
        Ok(())
    }
    pub(super) fn custom_queries(&self, path: &str, text: &str) -> Option<Vec<Value>> {
        self.queries.as_ref().map(|q| (q.0)(self, path, text))
    }
    pub(super) fn has_custom_queries(&self) -> bool {
        self.queries.is_some()
    }
    /// Add a keyword subfield to a text field. Use [`Self::try_keyword`] to check the field type now.
    #[must_use = "with_keyword returns the field with the new subfield"]
    pub fn with_keyword(mut self) -> Self {
        self.keyword_requested = true;
        if self.check_keyword_mode().is_err() {
            return self;
        }
        if self.keyword_subfield().is_none() {
            self = self.with_subfield(Field::raw("keyword", json!({"type":"keyword"})));
        }
        self
    }

    /// Add a keyword subfield, returning an error if the field is not text.
    pub fn try_keyword(self) -> Result<Self, String> {
        self.check_keyword_mode()?;
        Ok(self.with_keyword())
    }

    fn check_keyword_mode(&self) -> Result<(), String> {
        if self.ty() == "text" {
            Ok(())
        } else {
            Err("Only unstructured text can be used as keyword".into())
        }
    }
    pub fn sortable(self) -> Self {
        self.with_subfield(Field::raw(
            "sortable",
            json!({"type":"keyword","meta":{"type":"keyword"},"normalizer":"sortable_field_normalizer"}),
        ))
    }
    pub fn disjunctive(mut self) -> Self {
        self.disjunctive = true;
        self
    }
    /// Create a container field by kind with the given children.
    pub fn container(name: &str, kind: &str, children: Properties) -> Self {
        let mut f = Self::new(name, kind);
        f.children = children;
        f
    }
    pub fn to_raw(&self) -> Value {
        self.export(Properties::to_raw)
    }

    fn export(&self, export_fields: impl Fn(&Properties) -> Value) -> Value {
        let mut mapping = self.mapping.clone();
        if self.explicit_properties || !self.children.0.is_empty() {
            mapping["properties"] = export_fields(&self.children);
        }
        if let Some(subfields) = &self.subfields {
            mapping["fields"] = export_fields(subfields);
        }
        mapping
    }
    pub fn ty(&self) -> &str {
        self.mapping["type"]
            .as_str()
            .unwrap_or(if self.combo_sources.is_some() {
                "combo"
            } else {
                "object"
            })
    }
    pub fn kind(&self) -> &str {
        if self.combo_sources.is_some() {
            return "combo";
        }
        let ty = self.ty();
        self.mapping["meta"]["type"]
            .as_str()
            .filter(|kind| match ty {
                "text" => matches!(
                    *kind,
                    "address"
                        | "category"
                        | "combo"
                        | "email"
                        | "h_t_m_l"
                        | "image"
                        | "name"
                        | "long_text"
                        | "path"
                        | "searchable_number"
                        | "short_text"
                        | "tags"
                        | "text"
                        | "title"
                ),
                "keyword" => matches!(*kind, "identifier" | "case_sensitive_keyword" | "keyword"),
                "date" => matches!(*kind, "date" | "date_time"),
                "float" => *kind == "boost",
                "scaled_float" => *kind == "price",
                "flattened" | "flat_object" => *kind == "flat_object",
                _ => *kind == ty,
            })
            .unwrap_or(ty)
    }
    pub(crate) fn keyword_subfield(&self) -> Option<&Field> {
        self.subfield("keyword")
            .filter(|field| field.ty() == "keyword")
            .or_else(|| {
                self.subfields()
                    .iter()
                    .find(|field| field.name != "sortable" && field.ty() == "keyword")
            })
    }
    pub fn exact_name(&self, path: &str) -> Option<String> {
        if self.combo_sources.is_some() {
            return None;
        }
        if matches!(self.ty(), "text" | "match_only_text" | "search_as_you_type")
            && let Some(field) = self.keyword_subfield()
        {
            if field.mapping["index"] == false && field.mapping["doc_values"] == false {
                return None;
            }
            return Some(format!("{path}.{}", field.name));
        }
        if matches!(
            self.ty(),
            "text" | "match_only_text" | "completion" | "search_as_you_type"
        ) || self.mapping["index"] == false && self.mapping["doc_values"] == false
        {
            return None;
        }
        Some(path.into())
    }
    pub fn sort_name(&self, path: &str) -> Option<String> {
        if self.combo_sources.is_some() {
            return None;
        }
        if self
            .subfield("sortable")
            .is_some_and(|field| field.mapping.is_object() && field.mapping["doc_values"] != false)
        {
            return Some(format!("{path}.sortable"));
        }
        if self.ty().ends_with("_range")
            || self.mapping["doc_values"] == false
            || matches!(
                self.ty(),
                "object"
                    | "nested"
                    | "binary"
                    | "geo_shape"
                    | "geo_point"
                    | "text"
                    | "match_only_text"
                    | "dense_vector"
                    | "knn_vector"
                    | "completion"
                    | "search_as_you_type"
            )
        {
            return None;
        }
        Some(path.into())
    }

    pub fn has_fields(&self) -> bool {
        !self.subfields().is_empty() || !self.children.0.is_empty()
    }

    pub fn names(&self, path: &str) -> Vec<String> {
        if self.kind() == "name" {
            let prefix = self.name_prefix_subfield();
            let mut names = vec![path.to_owned()];
            if self.subfield(&prefix).is_some() {
                names.push(format!("{path}.{prefix}"));
            }
            return names;
        }
        std::iter::once(path.to_owned())
            .chain(self.subfields().iter().map(|field| format!("{path}.{}", field.name)))
            .collect()
    }

    pub fn search_analyzer<'a>(&'a self, analysis: &'a Analysis) -> &'a str {
        self.configured_search_analyzer().unwrap_or_else(|| {
            if analysis
                .component(super::analysis::Component::Analyzer, "default_search")
                .is_some()
            {
                "default_search"
            } else {
                "default"
            }
        })
    }

    pub(super) fn configured_search_analyzer(&self) -> Option<&str> {
        self.mapping["search_analyzer"]
            .as_str()
            .or(self.mapping["analyzer"].as_str())
            .or(self.restored_search_analyzer.as_deref())
    }
}
#[derive(Clone, Default, Debug)]
pub struct Properties(pub Vec<Field>, Option<String>, bool);
impl Properties {
    /// Resolve local field names against an object in the index mapping.
    pub fn name(&self) -> Option<&str> {
        self.1.as_deref()
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.2 = false;
        self.1 = Some(name.into()).filter(|name| !name.is_empty());
        self
    }

    pub fn with_nested_scope(self, path: impl Into<String>) -> Self {
        let mut props = self.with_name(path);
        props.2 = true;
        props
    }

    pub(crate) fn nested_scope(&self) -> Option<&str> {
        self.name().filter(|_| self.2)
    }

    pub(crate) fn qualified<'a>(&self, path: &'a str) -> std::borrow::Cow<'a, str> {
        if let Some(prefix) = &self.1
            && !path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('.'))
        {
            return format!("{prefix}.{path}").into();
        }
        path.into()
    }

    pub fn new(fields: impl IntoIterator<Item = Field>) -> Self {
        let mut props = Self::default();
        for f in fields {
            props.insert(f);
        }
        props
    }
    pub fn insert(&mut self, field: Field) {
        if let Some(f) = self.0.iter_mut().find(|f| f.name == field.name) {
            *f = field;
        } else {
            self.0.push(field);
        }
    }

    pub fn remove(&mut self, name: &str) -> Option<Field> {
        let index = self.0.iter().position(|field| field.name == name)?;
        Some(self.0.remove(index))
    }

    pub fn boost_field(&self) -> Option<(String, &Field)> {
        self.fields().into_iter().find(|(_, field)| field.kind() == "boost")
    }

    pub fn field_names(&self, include_containers: bool) -> Vec<String> {
        fn walk(props: &Properties, prefix: &str, include_containers: bool, names: &mut Vec<String>) {
            for field in &props.0 {
                if prefix.is_empty() && field.name == "_embeddings" {
                    continue;
                }
                let path = format!("{prefix}{}", field.name);
                let is_container = !field.children.0.is_empty();
                if include_containers || !is_container {
                    names.push(path.clone());
                }
                if is_container {
                    walk(&field.children, &format!("{path}."), include_containers, names);
                }
            }
        }
        let mut names = vec![];
        walk(self, "", include_containers, &mut names);
        if self.1.is_some() {
            names = names.iter().map(|name| self.qualified(name).into_owned()).collect();
        }
        names
    }
    pub fn from_raw(raw: &Value) -> Self {
        Self::new(
            raw.as_object()
                .into_iter()
                .flatten()
                .map(|(k, v)| Field::raw(k, v.clone())),
        )
    }
    pub fn to_raw(&self) -> Value {
        Value::Object(
            self.0
                .iter()
                .filter(|field| !field.mapping.is_null())
                .map(|f| (f.name.clone(), f.to_raw()))
                .collect(),
        )
    }
    pub fn resolve<'a>(&self, path: &'a str) -> Option<(&Field, Option<&'a str>)> {
        fn walk<'props, 'path>(
            props: &'props Properties,
            path: &'path str,
            offset: usize,
            nested: Option<&'path str>,
        ) -> Option<(&'props Field, Option<&'path str>)> {
            let rest = &path[offset..];
            if let Some(field) = props.0.iter().find(|field| field.name == rest) {
                return Some((field, nested));
            }
            for (end, _) in rest.rmatch_indices('.') {
                let Some(field) = props.0.iter().find(|field| field.name == rest[..end]) else {
                    continue;
                };
                let boundary = offset + end;
                let nested = if field.ty() == "nested" {
                    Some(&path[..boundary])
                } else {
                    nested
                };
                if let Some(found) = walk(&field.children, path, boundary + 1, nested).or_else(|| {
                    field
                        .subfields
                        .as_ref()
                        .and_then(|fields| walk(fields, path, boundary + 1, nested))
                }) {
                    return Some(found);
                }
            }
            None
        }
        let offset = self
            .1
            .as_ref()
            .and_then(|prefix| {
                path.strip_prefix(prefix)
                    .filter(|rest| rest.starts_with('.'))
                    .map(|_| prefix.len() + 1)
            })
            .unwrap_or(0);
        walk(self, path, offset, None)
    }
    pub fn fields(&self) -> Vec<(String, &Field)> {
        fn walk<'a>(props: &'a Properties, prefix: &str, out: &mut Vec<(String, &'a Field)>) {
            for f in &props.0 {
                let path = format!("{prefix}{}", f.name);
                if matches!(f.ty(), "object" | "nested") || !f.children.0.is_empty() {
                    walk(&f.children, &format!("{path}."), out);
                } else {
                    out.push((path, f));
                }
            }
        }
        let mut out = vec![];
        walk(self, "", &mut out);
        if self.1.is_some() {
            for (name, _) in &mut out {
                *name = self.qualified(name).into_owned();
            }
        }
        out
    }

    pub fn fields_of_type(&self, kind: &str) -> Vec<(String, &Field)> {
        self.fields()
            .into_iter()
            .filter(|(_, field)| field.kind() == kind)
            .collect()
    }

    pub fn to_raw_for(&self, engine: crate::engine::Engine) -> Value {
        fn convert(field: &Field, engine: crate::engine::Engine) -> Value {
            let mut raw = field.export(|children| children.to_raw_for(engine));
            if field.kind() == "flat_object" {
                raw["type"] = json!(match engine {
                    crate::engine::Engine::Elasticsearch => "flattened",
                    crate::engine::Engine::OpenSearch => "flat_object",
                });
            }
            vectors::convert(raw, engine)
        }
        Value::Object(
            self.0
                .iter()
                .filter(|field| !field.mapping.is_null())
                .map(|field| (field.name.clone(), convert(field, engine)))
                .collect(),
        )
    }
}

impl Properties {
    pub(crate) fn field_parent<'a>(&self, path: &'a str) -> Option<(&'a str, &'a str)> {
        let (field, _) = self.resolve(path)?;
        let leaf = path.strip_suffix(&field.name)?;
        let parent = if leaf.is_empty() { "" } else { leaf.strip_suffix('.')? };
        Some((parent, &path[leaf.len()..]))
    }

    pub(super) fn container_mut(&mut self, path: &str) -> Option<&mut Self> {
        if path.is_empty() {
            return Some(self);
        }
        let (end, index) = std::iter::once(path.len())
            .chain(path.rmatch_indices('.').map(|(index, _)| index))
            .find_map(|end| {
                self.0
                    .iter()
                    .position(|field| field.name == path[..end] && matches!(field.ty(), "object" | "nested"))
                    .map(|i| (end, i))
            })?;
        self.0[index]
            .children
            .container_mut(path.get(end + 1..).unwrap_or_default())
    }

    pub fn populate_combos(&self, source: &mut Value) {
        for (path, field) in self.fields() {
            if let Some(sources) = field.combo_sources() {
                crate::semantic::populate_combo(source, &path, sources, false, Some(self));
            }
        }
    }

    pub(super) fn combo_metadata(&self) -> Option<Value> {
        let fields: Vec<_> = self
            .fields()
            .into_iter()
            .filter_map(|(path, field)| {
                let sources = field.combo_sources()?;
                Some(json!({"path":path,"vectors":[],"combo":{"name":field.name,"sources":sources}}))
            })
            .collect();
        (!fields.is_empty()).then(|| json!({"version":1,"fields":fields}))
    }
}
