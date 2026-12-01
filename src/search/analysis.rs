//! Named analysis components and ordered analyzer pipelines.
use super::Properties;
use serde_json::{Value, json};
#[derive(Clone, Debug)]
pub struct Analysis {
    raw: Value,
}
impl Default for Analysis {
    fn default() -> Self {
        Self {
            raw: json!({"analyzer":{"default":{"tokenizer":"standard","char_filter":[],"filter":[]}},"filter":[],"char_filter":[],"tokenizer":{"standard":{"type":"standard","max_token_length":255}},"normalizer":[]}),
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
    pub fn register(&mut self, section: Component, name: &str, definition: Value) -> &mut Self {
        let entries = &mut self.raw[section.key()];
        if !entries.is_object() {
            *entries = json!({});
        }
        entries[name] = definition;
        self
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
        let mut analysis = self.clone();
        analysis.field_analyzers(props);
        let mut mapping = props.to_raw();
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
        json!({"settings":{"analysis":analysis.raw,"number_of_shards":shards,"number_of_replicas":replicas},"mappings":{"properties":mapping,"_meta":{"created_by":"sigmie","lib_version":env!("CARGO_PKG_VERSION"),"language":"no_lang"}}})
    }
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
#[derive(Clone, Debug)]
pub enum Synonym<'a> {
    Rule(&'a str),
    Equivalent(&'a [&'a str]),
    To { from: &'a [&'a str], to: &'a str },
}
pub fn synonyms(rules: &[Synonym<'_>], graph: bool, expand: bool) -> Value {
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
        .iter()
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
                    if let Some(prefix) =
                        field.mapping["fields"][format!("{}_text", field.name)]["analyzer"].as_str()
                    {
                        self.analyzer(prefix, "whitespace", &[], &["lowercase", "trim"]);
                    }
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
    ] {
        if let Some(s) = def.get(key).and_then(Value::as_str) {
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
