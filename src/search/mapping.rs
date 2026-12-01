use serde_json::{Value, json};

use super::analysis::Analysis;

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
    pub mapping: Value,
    pub children: Properties,
    pub disjunctive: bool,
    queries: Option<CustomQueries>,
    analyzer: Option<Box<Analysis>>,
    normalizer: Option<Box<Analysis>>,
    subfields: Properties,
}
impl Field {
    pub fn raw(name: impl Into<String>, mapping: Value) -> Self {
        let children = mapping
            .get("properties")
            .map(Properties::from_raw)
            .unwrap_or_default();
        Self {
            name: name.into(),
            mapping,
            children,
            disjunctive: false,
            queries: None,
            analyzer: None,
            normalizer: None,
            subfields: Properties::default(),
        }
    }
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
            "category" | "title" | "address" | "tags" | "path" | "long_text" | "short_text"
            | "email" | "searchable_number" | "name" | "h_t_m_l" | "image" => "text",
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
                f = f.keyword().sortable();
            }
            "tags" | "path" => f = f.keyword(),
            "identifier" => {
                f.mapping["fields"]["sortable"] = json!({"type":"long","meta":{"type":"long"}})
            }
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
            f.mapping["analyzer"] = json!("name_ngram_field_analyzer_4_5");
            f.mapping["fields"][format!("{name}_text")] = json!({"type":"text","meta":{"type":"text"},"analyzer":"name_text_field_analyzer_4"});
        }
        if kind == "price" || kind == "scaled_float" {
            f.mapping["scaling_factor"] = json!(100);
        }
        f
    }
    pub fn with_queries(
        mut self,
        factory: impl Fn(&Field, &str, &str) -> Vec<Value> + Send + Sync + 'static,
    ) -> Self {
        self.queries = Some(CustomQueries(std::sync::Arc::new(factory)));
        self
    }

    pub fn with_analyzer(mut self, name: &str, definitions: Analysis) -> Self {
        self.mapping["analyzer"] = json!(name);
        self.analyzer = Some(Box::new(definitions));
        self
    }

    pub fn with_normalizer(mut self, name: &str, definitions: Analysis) -> Self {
        self.mapping["normalizer"] = json!(name);
        self.normalizer = Some(Box::new(definitions));
        self
    }

    pub fn with_subfield(mut self, field: Field) -> Self {
        self.mapping["fields"][&field.name] = field.to_raw();
        self.subfields.insert(field);
        self
    }

    pub(super) fn register_analysis(&self, analysis: &mut Analysis) -> Result<(), String> {
        for definitions in self.analyzer.iter().chain(&self.normalizer) {
            analysis.register_field_components(definitions)?;
        }
        for field in self.children.0.iter().chain(&self.subfields.0) {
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
    pub fn keyword(mut self) -> Self {
        self.mapping["fields"]["keyword"] = json!({"type":"keyword"});
        self
    }
    pub fn sortable(mut self) -> Self {
        self.mapping["fields"]["sortable"] = json!({"type":"keyword","meta":{"type":"keyword"},"normalizer":"sortable_field_normalizer"});
        self
    }
    pub fn disjunctive(mut self) -> Self {
        self.disjunctive = true;
        self
    }
    pub fn container(name: &str, kind: &str, children: Properties) -> Self {
        let mut f = Self::new(name, kind);
        f.children = children;
        f
    }
    pub fn to_raw(&self) -> Value {
        let mut m = self.mapping.clone();
        if !self.children.0.is_empty() {
            m["properties"] = self.children.to_raw();
        }
        m
    }
    pub fn ty(&self) -> &str {
        self.mapping["type"].as_str().unwrap_or("object")
    }
    pub fn kind(&self) -> &str {
        self.mapping["meta"]["type"].as_str().unwrap_or(self.ty())
    }
    pub(crate) fn keyword_subfield(&self) -> Option<&str> {
        let fields = self.mapping["fields"].as_object()?;
        if fields
            .get("keyword")
            .is_some_and(|v| v["type"] == "keyword")
        {
            return Some("keyword");
        }
        fields
            .iter()
            .find(|(k, f)| {
                k.as_str() != "sortable"
                    && f["type"] == "keyword"
                    && (self.mapping["meta"]["type"].is_null()
                        || f.as_object().is_some_and(|o| o.len() == 1))
            })
            .map(|(k, _)| k.as_str())
    }
    pub(crate) fn exact_name(&self, path: &str) -> Option<String> {
        if let Some(name) = self.keyword_subfield() {
            let raw = &self.mapping["fields"][name];
            if raw["index"] == false && raw["doc_values"] == false {
                return None;
            }
            return Some(format!("{path}.{name}"));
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
    pub(crate) fn sort_name(&self, path: &str) -> Option<String> {
        if self.mapping["fields"]["sortable"].is_object()
            && self.mapping["fields"]["sortable"]["doc_values"] != false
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
}
#[derive(Clone, Default, Debug)]
pub struct Properties(pub Vec<Field>);
impl Properties {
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
                .map(|f| (f.name.clone(), f.to_raw()))
                .collect(),
        )
    }
    pub fn resolve<'a>(&self, path: &'a str) -> Option<(&Field, Option<&'a str>)> {
        let mut props = self;
        let mut pos = 0;
        let mut nested = None;
        for name in path.split('.') {
            let f = props.0.iter().find(|f| f.name == name)?;
            pos += name.len();
            if pos == path.len() {
                return Some((f, nested.map(|p| &path[..p])));
            }
            if f.ty() == "nested" {
                nested = Some(pos);
            }
            props = &f.children;
            pos += 1;
        }
        None
    }
    pub fn fields(&self) -> Vec<(String, &Field)> {
        fn walk<'a>(props: &'a Properties, prefix: &str, out: &mut Vec<(String, &'a Field)>) {
            for f in &props.0 {
                let path = format!("{prefix}{}", f.name);
                if f.children.0.is_empty() {
                    out.push((path, f));
                } else {
                    walk(&f.children, &format!("{path}."), out);
                }
            }
        }
        let mut out = vec![];
        walk(self, "", &mut out);
        out
    }
}
