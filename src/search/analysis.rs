//! Named analysis components and ordered analyzer pipelines.
use super::Properties;
use serde_json::{Value, json};
#[derive(Clone, Debug)]
pub struct Analysis {
    raw: Value,
    search_synonyms: Option<Value>,
    index_settings: serde_json::Map<String, Value>,
}
impl Default for Analysis {
    fn default() -> Self {
        Self {
            raw: json!({"analyzer":{"default":{"tokenizer":"standard","char_filter":[],"filter":[]}},"filter":[],"char_filter":[],"tokenizer":{"standard":{"type":"standard","max_token_length":255}},"normalizer":[]}),
            search_synonyms: None,
            index_settings: serde_json::Map::new(),
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub enum Component {
    Analyzer,
    Normalizer,
    Tokenizer,
    TokenFilter,
    CharFilter,
}
impl Component {
    fn key(self) -> &'static str {
        match self {
            Self::Analyzer => "analyzer",
            Self::Normalizer => "normalizer",
            Self::Tokenizer => "tokenizer",
            Self::TokenFilter => "filter",
            Self::CharFilter => "char_filter",
        }
    }
}
impl Analysis {
    pub fn from_raw(raw: Value) -> Result<Self, String> {
        if !raw.is_object() {
            return Err("Expected an analysis object.".into());
        }
        let mut out = Self {
            raw: json!({"analyzer":[],"normalizer":[],"tokenizer":[],"filter":[],"char_filter":[]}),
            search_synonyms: None,
            index_settings: serde_json::Map::new(),
        };
        for section in [
            Component::Tokenizer,
            Component::TokenFilter,
            Component::CharFilter,
            Component::Analyzer,
            Component::Normalizer,
        ] {
            let entries = &raw[section.key()];
            let v: Vec<_> = if let Some(obj) = entries.as_object() {
                obj.iter().map(|(k, v)| (k.clone(), v)).collect()
            } else if let Some(a) = entries.as_array() {
                a.iter()
                    .enumerate()
                    .map(|(i, v)| (i.to_string(), v))
                    .collect()
            } else if entries.is_null() {
                vec![]
            } else {
                return Err(format!("Expected named {} definitions.", section.key()));
            };
            for (name, def) in v {
                let def = restore_definition(section, def, None)?;
                out.register(section, &name, def);
            }
        }
        let pipelines = out.raw.clone();
        for group in ["analyzer", "normalizer"] {
            for pipeline in pipelines[group]
                .as_object()
                .into_iter()
                .flat_map(|m| m.values())
            {
                if let Some(tok) = pipeline["tokenizer"].as_str()
                    && matches!(tok, "standard" | "whitespace" | "keyword" | "letter")
                    && out.raw["tokenizer"].get(tok).is_none()
                {
                    out.register(
                        Component::Tokenizer,
                        tok,
                        restore_definition(Component::Tokenizer, &json!({"type":tok}), None)?,
                    );
                }
                for (key, section) in [
                    ("filter", Component::TokenFilter),
                    ("char_filter", Component::CharFilter),
                ] {
                    for name in pipeline[key]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        if out.raw[key].get(name).is_some() {
                            continue;
                        }
                        let ty = match (group, key, name) {
                            ("analyzer", "char_filter", "html_strip") => "html_strip",
                            (_, "filter", "ascii_folding" | "asciifolding") => "asciifolding",
                            (_, "filter", "lowercase" | "uppercase" | "decimal_digit") => name,
                            ("analyzer", "filter", "autocomplete_german_normalization") => {
                                "german_normalization"
                            }
                            ("analyzer", "filter", "trim" | "unique") => name,
                            _ => continue,
                        };
                        out.register(
                            section,
                            name,
                            restore_definition(section, &json!({"type":ty}), None)?,
                        );
                    }
                }
            }
        }
        Ok(out)
    }
    pub fn to_raw(&self) -> Value {
        self.raw.clone()
    }
    pub fn component(&self, section: Component, name: &str) -> Option<&Value> {
        self.raw[section.key()].get(name)
    }

    pub fn remove_stage(
        &mut self,
        pipeline: Component,
        name: &str,
        stage: Component,
        component: &str,
    ) -> bool {
        let Some(stages) = self
            .raw
            .get_mut(pipeline.key())
            .and_then(|pipelines| pipelines.get_mut(name))
            .and_then(|pipeline| pipeline.get_mut(stage.key()))
            .and_then(Value::as_array_mut)
        else {
            return false;
        };
        let count = stages.len();
        stages.retain(|stage| stage != component);
        stages.len() != count
    }

    /// Restore analysis from an index response or a settings object.
    pub fn from_settings(raw: &Value) -> Result<Self, String> {
        let settings = raw.get("settings").unwrap_or(raw);
        let mut analysis = settings
            .get("analysis")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if let Some(index_analysis) = settings["index"].get("analysis") {
            merge_objects(&mut analysis, index_analysis);
        }
        let object = settings
            .as_object()
            .ok_or("Expected an index settings object.")?;
        if let Some(flat) = object.get("index.analysis") {
            analysis = flat.clone();
        }
        for (key, value) in object {
            if let Some(path) = key.strip_prefix("index.analysis.") {
                set_path(&mut analysis, path, value.clone());
            }
        }
        Self::from_raw(analysis)
    }

    /// Apply index settings, resolving named analysis groups before dotted overrides.
    pub fn configure(&mut self, settings: &Value) -> Result<&mut Self, String> {
        let settings = settings
            .as_object()
            .ok_or("Expected an index settings object.")?;
        let mut updated = self.raw.clone();
        for key in ["analysis", "index.analysis"] {
            if let Some(value) = settings.get(key) {
                let groups = value.as_object().ok_or("Expected an analysis object.")?;
                for (group, definitions) in groups {
                    extend_section(&mut updated[group], definitions)?;
                }
            }
        }
        let paths = settings.iter().filter_map(|(key, value)| {
            let key = key.strip_prefix("index.").unwrap_or(key);
            Some((key.strip_prefix("analysis.")?, value))
        });
        for (path, value) in paths.clone().filter(|(path, _)| !path.contains('.')) {
            extend_section(&mut updated[path], value)?;
        }
        for (path, value) in paths.filter(|(path, _)| path.contains('.')) {
            set_path(&mut updated, path, value.clone());
        }
        Self::from_raw(updated.clone())?;
        self.raw = updated;
        for (key, value) in settings {
            let key = key.strip_prefix("index.").unwrap_or(key);
            if key != "analysis" && !key.starts_with("analysis.") {
                self.index_settings.insert(key.into(), value.clone());
            }
        }
        Ok(self)
    }

    pub fn search_synonyms(&mut self, rules: &[Synonym<'_>]) -> &mut Self {
        self.search_synonyms = Some(synonyms(rules, true, true));
        self
    }
    pub fn register(&mut self, section: Component, name: &str, definition: Value) -> &mut Self {
        let entries = &mut self.raw[section.key()];
        if !entries.is_object() {
            *entries = json!({});
        }
        entries[name] = definition;
        self
    }

    /// Add analysis definitions from field pipelines without replacing shared components.
    pub fn register_field_components(
        &mut self,
        field_analysis: &Self,
    ) -> Result<&mut Self, String> {
        let components = [
            Component::Tokenizer,
            Component::TokenFilter,
            Component::CharFilter,
            Component::Analyzer,
            Component::Normalizer,
        ]
        .into_iter()
        .flat_map(|section| {
            field_analysis.raw[section.key()]
                .as_object()
                .into_iter()
                .flatten()
                .map(move |(name, definition)| (section, name, definition))
        });
        for (section, name, definition) in components.clone() {
            if matches!(
                section,
                Component::Tokenizer | Component::TokenFilter | Component::CharFilter
            ) && let Some(existing) = self.component(section, name)
                && restore_definition(section, existing, None)?
                    != restore_definition(section, definition, None)?
            {
                return Err(duplicate_component(section, name));
            }
        }
        for (section, name, definition) in components {
            self.register(section, name, definition.clone());
        }
        Ok(self)
    }
    pub fn analyzer(
        &mut self,
        name: &str,
        tokenizer: &str,
        chars: &[&str],
        filters: &[&str],
    ) -> &mut Self {
        self.register(
            Component::Analyzer,
            name,
            json!({"tokenizer":tokenizer,"char_filter":chars,"filter":filters}),
        )
    }
    pub fn pipeline(&mut self, name: &str) -> AnalyzerPipeline<'_> {
        if self.raw["analyzer"].get(name).is_none() {
            self.analyzer(name, "standard", &[], &[]);
        }
        AnalyzerPipeline {
            analysis: self,
            name: name.into(),
        }
    }
    pub fn normalizer(&mut self, name: &str, chars: &[&str], filters: &[&str]) -> &mut Self {
        self.register(
            Component::Normalizer,
            name,
            json!({"type":"custom","char_filter":chars,"filter":filters}),
        )
    }
    pub fn index_body(&self, props: &Properties, shards: u32, replicas: u32) -> Value {
        self.try_index_body(props, shards, replicas)
            .expect("Invalid analysis settings")
    }

    pub fn try_index_body(
        &self,
        props: &Properties,
        shards: u32,
        replicas: u32,
    ) -> Result<Value, String> {
        self.try_index_body_for(
            props,
            shards,
            replicas,
            crate::engine::Engine::Elasticsearch,
        )
    }

    pub fn try_index_body_for(
        &self,
        props: &Properties,
        shards: u32,
        replicas: u32,
        engine: crate::engine::Engine,
    ) -> Result<Value, String> {
        let mut analysis = self.clone();
        for field in &props.0 {
            field.register_analysis(&mut analysis)?;
        }
        analysis.field_analyzers(props);
        let default = &analysis.raw["analyzer"]["default"];
        if default["type"].as_str().is_some_and(|kind| kind != "custom")
            && (default.get("tokenizer").is_some()
                || ["filter", "char_filter"].iter().any(|key| {
                    default.get(*key).is_some_and(|stages| {
                        stages.as_array().is_none_or(|stages| !stages.is_empty())
                    })
                }))
        {
            return Err("The default analyzer must be custom to configure its pipeline.".into());
        }
        let mut mapping = props.to_raw_for(engine);
        if mapping.get("_embeddings").is_none() {
            mapping["_embeddings"] = json!({"type":"object","properties":{}});
        }
        fn register(a: &mut Analysis, v: &Value) {
            if let Some(map) = v.as_object() {
                if let Some(n) = map.get("normalizer").and_then(Value::as_str)
                    && n.ends_with("_field_normalizer")
                    && a.raw["normalizer"].get(n).is_none()
                {
                    a.normalizer(n, &[], &["lowercase"]);
                }
                for child in map.values() {
                    register(a, child);
                }
            }
        }
        register(&mut analysis, &mapping);
        if analysis.search_synonyms.is_some()
            || (analysis
                .component(Component::Analyzer, "default_with_synonyms")
                .is_none()
                && has_synonym_field(&mapping))
        {
            analysis.register_search_synonyms()?;
        }
        let mut index_settings = analysis.index_settings;
        if engine == crate::engine::Engine::OpenSearch
            && props
                .fields()
                .iter()
                .any(|(_, field)| matches!(field.ty(), "dense_vector" | "knn_vector"))
        {
            index_settings.entry("knn").or_insert(json!(true));
        }
        let mut settings = Value::Object(index_settings);
        settings["analysis"] = analysis.raw;
        settings["number_of_shards"] = json!(shards);
        settings["number_of_replicas"] = json!(replicas);
        let mut meta = json!({"created_by":"sigmie","lib_version":env!("CARGO_PKG_VERSION"),"language":"no_lang"});
        if let Some(combos) = props.combo_metadata() {
            meta["_sigmie_fields"] = combos;
        }
        Ok(json!({"settings":settings,"mappings":{"properties":mapping,"_meta":meta}}))
    }

    fn register_search_synonyms(&mut self) -> Result<(), String> {
        let default = self.raw["analyzer"]
            .get("default")
            .cloned()
            .unwrap_or_else(|| json!({"tokenizer":"standard","filter":["lowercase"]}));
        let default = restore_definition(Component::Analyzer, &default, None)?;
        if default["type"].as_str().is_some_and(|ty| ty != "custom") {
            return Err("Search synonyms require a custom default analyzer.".into());
        }

        let mut name = "search_synonyms".to_owned();
        let mut suffix = 2;
        while self.component(Component::TokenFilter, &name).is_some() {
            name = format!("search_synonyms_{suffix}");
            suffix += 1;
        }
        let mut before = Vec::new();
        let mut after = Vec::new();
        for filter in default["filter"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let ty = self.raw["filter"][filter]["type"]
                .as_str()
                .unwrap_or(filter);
            match ty {
                "shingle"
                | "ngram"
                | "edge_ngram"
                | "word_delimiter"
                | "word_delimiter_graph"
                | "multiplexer"
                | "fingerprint"
                | "common_grams"
                | "min_hash"
                | "limit" => (),
                "stop" | "keep" | "keep_types" | "length" | "unique" => after.push(filter),
                _ => before.push(filter),
            }
        }
        before.push(&name);
        before.extend(after);
        let tokenizer = default["tokenizer"].as_str().unwrap_or("standard");
        let chars: Vec<_> = default["char_filter"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        self.analyzer("default_with_synonyms", tokenizer, &chars, &before);
        self.register(
            Component::TokenFilter,
            &name,
            self.search_synonyms
                .clone()
                .unwrap_or_else(|| synonyms(&[], true, true)),
        );
        Ok(())
    }
}

fn has_synonym_field(properties: &Value) -> bool {
    properties
        .as_object()
        .into_iter()
        .flat_map(|fields| fields.values())
        .any(|field| {
            field["search_analyzer"] == "default_with_synonyms"
                || has_synonym_field(&field["fields"])
                || has_synonym_field(&field["properties"])
        })
}

fn duplicate_component(section: Component, name: &str) -> String {
    let label = match section {
        Component::Tokenizer => "Tokenizer name",
        Component::TokenFilter => "Token filter",
        Component::CharFilter => "Char filter name",
        _ => "Analysis component",
    };
    format!("{label} `{name}` already exists.")
}

fn merge_objects(target: &mut Value, source: &Value) {
    match (target.as_object_mut(), source.as_object()) {
        (Some(target), Some(source)) => {
            for (key, value) in source {
                merge_objects(target.entry(key).or_insert(Value::Null), value);
            }
        }
        _ => *target = source.clone(),
    }
}

fn set_path(target: &mut Value, path: &str, value: Value) {
    if !target.is_object() {
        *target = json!({});
    }
    if let Some((group, rest)) = path.split_once('.') {
        set_path(&mut target[group], rest, value);
    } else {
        target[path] = value;
    }
}

fn extend_section(target: &mut Value, source: &Value) -> Result<(), String> {
    let mut entries = target.as_object().cloned().unwrap_or_default();
    if let Some(named) = source.as_object() {
        entries.extend(named.clone());
    } else if let Some(list) = source.as_array() {
        entries.extend(
            list.iter()
                .cloned()
                .enumerate()
                .map(|(i, v)| (i.to_string(), v)),
        );
    } else {
        return Err("Expected named analysis components.".into());
    }
    *target = Value::Object(entries);
    Ok(())
}
/// Adds components to a named analyzer in the order callers declare them.
pub struct AnalyzerPipeline<'a> {
    analysis: &'a mut Analysis,
    name: String,
}
impl AnalyzerPipeline<'_> {
    pub fn tokenizer(&mut self, name: &str, settings: Value) -> &mut Self {
        self.analysis.register(Component::Tokenizer, name, settings);
        self.analysis.raw["analyzer"][&self.name]["tokenizer"] = json!(name);
        self
    }
    pub fn token_filter(&mut self, name: &str, settings: Value) -> Result<&mut Self, String> {
        self.append(Component::TokenFilter, name, settings)
    }
    pub fn char_filter(&mut self, name: &str, settings: Value) -> Result<&mut Self, String> {
        self.append(Component::CharFilter, name, settings)
    }
    fn append(
        &mut self,
        kind: Component,
        name: &str,
        settings: Value,
    ) -> Result<&mut Self, String> {
        if let Some(existing) = self.analysis.component(kind, name)
            && restore_definition(kind, existing, None)?
                != restore_definition(kind, &settings, None)?
        {
            return Err(duplicate_component(kind, name));
        }
        let pipeline = &mut self.analysis.raw["analyzer"][&self.name][kind.key()];
        if pipeline.is_null() {
            *pipeline = json!([]);
        }
        pipeline
            .as_array_mut()
            .ok_or("Expected a list in the analyzer pipeline.")?
            .push(json!(name));
        self.analysis.register(kind, name, settings);
        Ok(self)
    }
}

pub fn mapping_filter(pairs: &[(&str, &str)]) -> Value {
    fn literal(s: &str) -> String {
        let mut out = String::new();
        for (i, c) in s.char_indices() {
            if c == '\\' {
                out.push_str("\\\\");
            } else if c == ' ' && (i == 0 || i + 1 == s.len())
                || c <= '\u{1f}'
                || matches!(c, '\u{85}' | '\u{2028}' | '\u{2029}')
                || c == '=' && s[i + 1..].starts_with('>')
            {
                out.push_str(&format!("\\u{:04x}", c as u32));
            } else {
                out.push(c);
            }
        }
        out
    }
    json!({"type":"mapping","mappings":pairs.iter().map(|(a,b)|format!("{} => {}",literal(a),literal(b))).collect::<Vec<_>>()})
}

/// Build a component with an ordered list-valued engine option.
pub fn list_component(
    ty: &str,
    option: &str,
    values: impl IntoIterator<Item = impl AsRef<str>>,
) -> Value {
    let values: Vec<_> = values
        .into_iter()
        .map(|value| json!(value.as_ref()))
        .collect();
    json!({"type":ty,(option):values})
}

pub fn stemmer_overrides<'a>(rules: impl IntoIterator<Item = (&'a str, &'a [&'a str])>) -> Value {
    let rules = rules
        .into_iter()
        .map(|(to, from)| format!("{} => {to}", from.join(", ")));
    list_component("stemmer_override", "rules", rules)
}

#[derive(Clone, Debug)]
pub enum Synonym<'a> {
    Rule(&'a str),
    Equivalent(&'a [&'a str]),
    To { from: &'a [&'a str], to: &'a str },
}
pub fn synonyms<'a, 'r: 'a>(
    rules: impl IntoIterator<Item = &'a Synonym<'r>>,
    graph: bool,
    expand: bool,
) -> Value {
    fn escape(s: &str) -> String {
        s.chars().fold(String::new(), |mut out, c| {
            if matches!(c, '\\' | ',' | '=' | '#') {
                out.push('\\');
            }
            out.push(c);
            out
        })
    }
    fn terms(values: &[&str]) -> String {
        values
            .iter()
            .map(|s| escape(s))
            .collect::<Vec<_>>()
            .join(", ")
    }
    let rules: Vec<_> = rules
        .into_iter()
        .map(|r| match r {
            Synonym::Rule(s) => s.to_string(),
            Synonym::Equivalent(v) => terms(v),
            Synonym::To { from, to } => format!("{} => {}", terms(from), escape(to)),
        })
        .collect();
    json!({"type":if graph{"synonym_graph"}else{"synonym"},"expand":expand,"synonyms":rules})
}
impl Analysis {
    fn field_analyzers(&mut self, properties: &Properties) {
        for (_, field) in properties.fields() {
            let Some(name) = field.mapping["analyzer"].as_str() else {
                continue;
            };
            if field.kind() == "name"
                && let Some(prefix) =
                    field.mapping["fields"][field.name_prefix_subfield()]["analyzer"].as_str()
                && prefix.starts_with("name_text_field_analyzer_")
                && self.component(Component::Analyzer, prefix).is_none()
            {
                self.analyzer(prefix, "whitespace", &[], &["lowercase", "trim"]);
            }
            if self.raw["analyzer"].get(name).is_some() {
                continue;
            }
            match field.kind() {
                "title" | "address" => {
                    self.analyzer(name, "standard", &[], &["lowercase"]);
                }
                "tags" => {
                    let id = format!("{name}_hash");
                    self.register(Component::CharFilter, &id, mapping_filter(&[("#", "")]));
                    self.analyzer(name, "standard", &[&id], &["lowercase"]);
                }
                "path" => {
                    self.analyzer(name, "path_hierarchy", &[], &["lowercase"]);
                }
                "email" => {
                    let id = format!("{name}_pattern");
                    self.register(
                        Component::Tokenizer,
                        &id,
                        json!({"type":"pattern","pattern":"(@|\\.)"}),
                    );
                    self.analyzer(name, &id, &[], &["lowercase"]);
                }
                "searchable_number" => {
                    let id = format!("{name}_digits");
                    self.register(
                        Component::CharFilter,
                        &id,
                        json!({"type":"pattern_replace","pattern":"[^0-9]","replacement":""}),
                    );
                    self.analyzer(name, "standard", &[&id], &["lowercase"]);
                }
                "h_t_m_l" => {
                    self.analyzer(
                        name,
                        "standard",
                        &["html_strip"],
                        &["trim", "lowercase", "unique"],
                    );
                }
                "name" => {
                    let id = format!("{name}_ngram");
                    let mut grams = name.rsplit('_').take(2).map(|p| p.parse::<u32>().ok());
                    let max = grams.next().flatten().unwrap_or(5);
                    let min = grams.next().flatten().unwrap_or(4);
                    self.register(Component::TokenFilter,&id,json!({"type":"ngram","min_gram":min,"max_gram":max,"preserve_original":false}));
                    self.analyzer(name, "whitespace", &[], &[&id, "lowercase"]);
                }
                _ => (),
            }
        }
    }
}

/// Rebuild one saved definition. A registered type alias can supply its canonical engine name.
pub fn restore_definition(
    section: Component,
    raw: &Value,
    canonical_type: Option<&str>,
) -> Result<Value, String> {
    let mut def = raw
        .as_object()
        .cloned()
        .ok_or("Expected an analysis component object.")?;
    if let Some(ty) = canonical_type {
        def.insert("type".into(), json!(ty));
    }
    let ty = def
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("custom")
        .to_owned();
    let defaults = match (section, ty.as_str()) {
        (Component::Tokenizer, "pattern") => json!({"pattern":r"\W+"}),
        (Component::Tokenizer, "simple_pattern" | "simple_pattern_split") => json!({"pattern":""}),
        (Component::CharFilter, "pattern_replace") => json!({"replacement":""}),
        (Component::TokenFilter, "limit") => json!({"max_token_count":1}),
        (Component::Tokenizer, "standard") => json!({"max_token_length":255}),
        (Component::Tokenizer, "ngram") => json!({"min_gram":1,"max_gram":2,"token_chars":[]}),
        (Component::Tokenizer, "path_hierarchy") => json!({"delimiter":"/"}),
        (Component::TokenFilter, "ngram") => {
            json!({"min_gram":1,"max_gram":2,"preserve_original":false})
        }
        (Component::TokenFilter, "shingle") => json!({"min_shingle_size":2,"max_shingle_size":2}),
        (Component::TokenFilter, "synonym" | "synonym_graph") => json!({"expand":true}),
        (Component::TokenFilter, "unique") => json!({"only_on_same_position":false}),
        (Component::Analyzer, "custom") => json!({"char_filter":[],"filter":[]}),
        (Component::Normalizer, "custom") => json!({"type":"custom","char_filter":[],"filter":[]}),
        _ => json!({}),
    };
    for (k, v) in defaults.as_object().unwrap() {
        def.entry(k).or_insert_with(|| v.clone());
    }
    for key in [
        "char_filter",
        "filter",
        "mappings",
        "escaped_tags",
        "token_chars",
        "stopwords",
    ] {
        if let Some(s) = def.get(key).and_then(Value::as_str) {
            if key == "stopwords" && !s.contains(',') {
                continue;
            }
            let csv = s.trim_end_matches(',');
            let list: Vec<_> = if csv.is_empty() {
                vec![]
            } else {
                csv.split(',')
                    .map(|s| s.trim_matches(|c| c as u32 <= 32))
                    .collect()
            };
            def.insert(key.into(), json!(list));
        }
    }
    Ok(Value::Object(def))
}
