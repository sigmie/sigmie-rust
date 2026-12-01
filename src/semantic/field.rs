use std::collections::HashMap;

use serde_json::{Value, json};
use crate::vector::{average, normalize};
use super::{Result, SemanticEngine, SemanticError};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Similarity {
    #[default]
    Cosine,
    Euclidean,
    DotProduct,
    MaxInnerProduct,
}

impl Similarity {
    pub fn elasticsearch_name(self) -> &'static str {
        match self {
            Self::Cosine => "cosine",
            Self::Euclidean => "l2_norm",
            Self::DotProduct => "dot_product",
            Self::MaxInnerProduct => "max_inner_product",
        }
    }

    fn opensearch_name(self) -> &'static str {
        match self {
            Self::Cosine => "cosinesimil",
            Self::Euclidean => "l2",
            Self::DotProduct | Self::MaxInnerProduct => "innerproduct",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Strategy {
    #[default]
    Concatenate,
    Average,
    ScriptScore,
}

impl Strategy {
    fn suffix(self) -> &'static str {
        match self {
            Self::Concatenate => "concat",
            Self::Average => "avg",
            Self::ScriptScore => "script",
        }
    }

    pub fn prepare(self, values: &[String]) -> Vec<String> {
        match self {
            Self::Concatenate => vec![values.join(" ")],
            _ => values.to_vec(),
        }
    }

    pub fn format(self, vectors: &[Vec<f64>], normalized: bool) -> Result<Value> {
        let format = |vector: &[f64]| if normalized { normalize(vector) } else { vector.to_vec() };
        match self {
            Self::ScriptScore => Ok(Value::Array(vectors.iter().map(|v| json!({"vector": format(v)})).collect())),
            Self::Average if vectors.len() > 1 => {
                let samples: Vec<_> = vectors.iter().map(Vec::as_slice).collect();
                Ok(json!(format(&average(&samples)?)))
            }
            _ => Ok(json!(format(vectors.first().map_or(&[], Vec::as_slice)))),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FieldKind {
    #[default]
    Text,
    Image,
    Completion,
    Combo(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct VectorField {
    pub dimensions: usize,
    pub similarity: Option<Similarity>,
    pub normalize: bool,
    pub api: Option<String>,
    pub search_api: Option<String>,
    pub boosted_by: Option<String>,
    pub m: Option<usize>,
    pub ef_construction: Option<usize>,
    accuracy: Option<u8>,
    index_type: String,
}

impl Default for VectorField {
    fn default() -> Self {
        Self {
            dimensions: 256,
            similarity: None,
            normalize: true,
            api: None,
            search_api: None,
            boosted_by: None,
            m: None,
            ef_construction: None,
            accuracy: None,
            index_type: "hnsw".into(),
        }
    }
}

impl VectorField {
    pub fn accuracy(level: u8, dimensions: usize) -> Result<Self> {
        if !(1..=7).contains(&level) || dimensions == 0 {
            return Err(SemanticError::Configuration("Accuracy must be 1 through 7 with positive dimensions.".into()));
        }
        Ok(Self { accuracy: Some(level), dimensions, ..Self::default() })
    }

    pub fn index_type(&mut self, kind: &str) -> Result<&mut Self> {
        if !matches!(kind, "hnsw" | "int8_hnsw" | "int4_hnsw" | "bbq_hnsw" | "flat" | "int8_flat" | "int4_flat" | "bbq_flat") {
            return Err(SemanticError::Configuration(format!("Unknown vector index type {kind}.")));
        }
        self.index_type = kind.to_owned();
        Ok(self)
    }

    pub fn strategy(&self) -> Strategy {
        match self.accuracy {
            Some(2..=6) => Strategy::Average,
            Some(7) => Strategy::ScriptScore,
            _ => Strategy::Concatenate,
        }
    }

    pub fn effective_similarity(&self, kind: &FieldKind) -> Similarity {
        self.similarity.unwrap_or_else(|| {
            if self.boosted_by.is_some() {
                Similarity::DotProduct
            } else if matches!(kind, FieldKind::Image) {
                Similarity::Euclidean
            } else {
                Similarity::Cosine
            }
        })
    }

    pub fn name(&self, kind: &FieldKind) -> String {
        let dims = self.dimensions;
        let (m, efc) = self.graph_parameters();
        let strategy = self.strategy();
        let prefix = match (strategy, self.index_type.as_str()) {
            (Strategy::ScriptScore, _) => format!("exact_dims{dims}"),
            (_, "hnsw") => format!("m{m}_efc{efc}_dims{dims}"),
            (_, index) if index.ends_with("flat") => format!("{index}_dims{dims}"),
            (_, index) => format!("{index}_m{m}_efc{efc}_dims{dims}"),
        };
        format!("{prefix}_{}_{}", self.effective_similarity(kind).elasticsearch_name(), strategy.suffix())
    }

    fn graph_parameters(&self) -> (usize, usize) {
        let (m, ef) = match self.accuracy {
            Some(1) => (12, 60),
            Some(2) => (16, 100),
            Some(3) => (24, 150),
            Some(4) => (32, 200),
            Some(5) => (40, 300),
            Some(6) => (48, 400),
            _ => (64, 300),
        };

        let scale = if matches!(self.accuracy, Some(1..=6)) {
            (self.dimensions as f64 / 256.0).sqrt()
        } else {
            1.0
        };

        (
            self.m.unwrap_or(((m as f64 * scale).round() as usize).min(64)),
            self.ef_construction.unwrap_or(((ef as f64 * scale).round() as usize).min(500)),
        )
    }

    pub(super) fn validate_engine(&self, engine: SemanticEngine) -> Result<()> {
        if self.dimensions == 0 {
            return Err(SemanticError::Configuration("Vector dimensions must be positive.".into()));
        }
        if engine == SemanticEngine::OpenSearch && self.strategy() != Strategy::ScriptScore && self.index_type != "hnsw" {
            return Err(SemanticError::Configuration(format!("OpenSearch does not support the {} vector index type.", self.index_type)));
        }
        Ok(())
    }

    pub fn mapping(&self, kind: &FieldKind, engine: SemanticEngine) -> Result<Value> {
        self.validate_engine(engine)?;
        let mut similarity = self.effective_similarity(kind);
        if engine == SemanticEngine::Elasticsearch && similarity == Similarity::DotProduct
            && (!self.normalize || self.boosted_by.is_some()) {
            similarity = Similarity::MaxInnerProduct;
        }
        let dims = self.dimensions;
        let (m, ef_construction) = self.graph_parameters();
        Ok(match (engine, self.strategy()) {
            (SemanticEngine::Elasticsearch, Strategy::ScriptScore) => {
                json!({"type": "nested", "properties": {"vector": {"type": "dense_vector", "dims": dims, "index": false}}})
            }
            (SemanticEngine::OpenSearch, Strategy::ScriptScore) => {
                json!({"type": "nested", "properties": {"vector": {"type": "knn_vector", "dimension": dims}}})
            }
            (SemanticEngine::Elasticsearch, _) => {
                let options = if self.index_type.ends_with("flat") {
                    json!({"type": self.index_type})
                } else {
                    json!({"type": self.index_type, "m": m, "ef_construction": ef_construction})
                };
                json!({"type": "dense_vector", "dims": dims, "index": true, "similarity": similarity.elasticsearch_name(), "index_options": options})
            }
            (SemanticEngine::OpenSearch, _) => {
                json!({"type": "knn_vector", "dimension": dims, "method": {
                    "name": "hnsw", "engine": "lucene", "space_type": similarity.opensearch_name(),
                    "parameters": {"m": m, "ef_construction": ef_construction}
                }})
            }
        })
    }
}

#[derive(Clone, Debug)]
pub struct SemanticField {
    pub path: String,
    pub kind: FieldKind,
    pub vectors: Vec<VectorField>,
    pub weight: f64,
}

impl SemanticField {
    pub fn new(path: impl Into<String>, vectors: impl IntoIterator<Item = VectorField>) -> Self {
        Self { path: path.into(), kind: FieldKind::Text, vectors: vectors.into_iter().collect(), weight: 1.0 }
    }

    pub fn named_vectors(&self) -> impl Iterator<Item = (&VectorField, String)> {
        let mut occurrences = HashMap::new();
        self.vectors.iter().map(move |vector| {
            let name = vector.name(&self.kind);
            let occurrence = occurrences.entry(name.clone()).or_insert(0_u32);
            *occurrence += 1;
            let name = if *occurrence == 1 { name } else { format!("{name}_{occurrence}") };
            (vector, name)
        })
    }
}

pub fn embedding_mapping(fields: &[SemanticField], engine: SemanticEngine) -> Result<Value> {
    let mut root = json!({"type": "object", "properties": {}});
    for field in fields {
        let mut node = &mut root["properties"];
        for segment in field.path.split('.') {
            if node.get(segment).is_none() {
                node[segment] = json!({"type": "object", "properties": {}});
            }
            node = &mut node[segment]["properties"];
        }
        for (vector, name) in field.named_vectors() {
            node[name] = vector.mapping(&field.kind, engine)?;
        }
    }
    Ok(root)
}
