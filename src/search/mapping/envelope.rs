use serde_json::Value;

use super::{Field, Properties, vectors};
use crate::search::analysis::{Analysis, Component};

/// A stored mapping envelope keeps engine mapping options and Sigmie field definitions.
#[derive(Clone, Debug)]
pub struct Mappings {
    pub properties: Properties,
    pub analysis: Analysis,
    raw: Value,
}

impl Mappings {
    pub fn from_raw(raw: &Value) -> Result<Self, String> {
        let mapping = raw.get("mappings").unwrap_or(raw);
        if !mapping.is_object() {
            return Err("Expected an index mapping object.".into());
        }
        let analysis = Analysis::from_settings(raw)?;
        let mut properties = Properties::from_raw(&mapping["properties"]);
        if analysis.component(Component::Analyzer, "default_search").is_some() {
            fn restore_default_search(properties: &mut Properties) {
                for field in &mut properties.0 {
                    if matches!(field.ty(), "text" | "search_as_you_type") {
                        field.restored_search_analyzer = Some("default_search".into());
                    }
                    restore_default_search(&mut field.children);
                    if let Some(subfields) = &mut field.subfields {
                        restore_default_search(subfields);
                    }
                }
            }
            restore_default_search(&mut properties);
        }
        let definitions = &mapping["_meta"]["_sigmie_fields"];
        if definitions["version"] == 1 {
            for definition in definitions["fields"].as_array().into_iter().flatten() {
                let (Some(path), Some(name), Some(sources)) = (
                    definition["path"].as_str(),
                    definition["combo"]["name"].as_str(),
                    definition["combo"]["sources"].as_array(),
                ) else {
                    continue;
                };
                let Some(parent) = path.strip_suffix(name).and_then(|prefix| {
                    if prefix.is_empty() {
                        Some("")
                    } else {
                        prefix.strip_suffix('.')
                    }
                }) else {
                    continue;
                };
                let Some(sources) = sources.iter().map(Value::as_str).collect::<Option<Vec<_>>>() else {
                    continue;
                };
                if let Some(fields) = properties.container_mut(parent) {
                    if let Some(field) = fields.0.iter_mut().find(|field| field.name == name) {
                        field.combo_sources = Some(sources.into_iter().map(str::to_owned).collect());
                    } else {
                        fields.insert(Field::combo(name, sources));
                    }
                }
            }
        }
        let mut raw = mapping.clone();
        if definitions["version"] == 1
            && let Some(fields) = raw
                .pointer_mut("/_meta/_sigmie_fields/fields")
                .and_then(Value::as_array_mut)
        {
            let previous_count = fields.len();
            fields.retain(|definition| {
                !definition["combo"].is_object()
                    || definition["path"]
                        .as_str()
                        .is_none_or(|path| properties.resolve(path).is_some())
            });
            if previous_count > 0 && fields.is_empty() {
                raw["_meta"]
                    .as_object_mut()
                    .expect("metadata is an object")
                    .remove("_sigmie_fields");
            }
        }
        Ok(Self {
            properties,
            analysis,
            raw,
        })
    }

    pub fn to_raw(&self, engine: crate::engine::Engine) -> Value {
        let mut raw = self.raw.clone();
        raw["properties"] = self.properties.to_raw_for(engine);
        raw
    }

    pub fn semantic_fields(&self) -> Result<Vec<crate::semantic::SemanticField>, String> {
        use crate::semantic::{FieldKind, SemanticField};
        let schema = &self.raw["_meta"]["_sigmie_fields"];
        if schema["version"] != 1 {
            return Ok(vec![]);
        }
        let mut fields = Vec::new();
        for definition in schema["fields"].as_array().into_iter().flatten() {
            let Some(path) = definition["path"].as_str() else {
                continue;
            };
            let Some((mapped, _)) = self.properties.resolve(path) else {
                continue;
            };
            let vectors = definition["vectors"]
                .as_array()
                .into_iter()
                .flatten()
                .map(vectors::restore_definition)
                .collect::<Result<Vec<_>, _>>()?;
            let mut field = SemanticField::new(path, vectors);
            field.kind = match definition["kind"].as_str() {
                Some("image") => FieldKind::Image,
                Some("completion") => FieldKind::Completion,
                _ => mapped.semantic_kind(),
            };
            field.weight = definition["weight"].as_f64().unwrap_or(1.0);
            fields.push(field);
        }
        Ok(fields)
    }
}
