use std::collections::HashMap;

use serde_json::{Value, json};

use super::{
    EmbedInput, EmbeddingProvider, ImageInput, Result, SemanticError, SemanticField, Similarity, Strategy, VectorField,
    VectorPool, is_blank,
};
use crate::search::query as dsl;
use crate::vector::{is_normalized, normalize};

pub use crate::engine::Engine as SemanticEngine;

#[derive(Clone, Debug, PartialEq)]
pub enum SemanticInput {
    Text(String),
    Image(ImageInput),
    Vector(Vec<f64>),
}

impl SemanticInput {
    /// Use an HTTP(S) URL, image data URI, or base64-encoded image in a query.
    pub fn image(source: &str) -> Result<Self> {
        ImageInput::parse(source).map(Self::Image)
    }

    fn embedding(&self, dimensions: usize) -> Option<EmbedInput> {
        match self {
            Self::Text(text) if !is_blank(text) => Some(EmbedInput::new(text, Some(dimensions))),
            Self::Image(image) => Some(EmbedInput::image(image.clone(), Some(dimensions))),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SemanticQuery {
    pub input: SemanticInput,
    pub fields: Option<Vec<String>>,
    pub dimensions: Option<usize>,
    pub vector_field: Option<String>,
    pub weight: f64,
}

impl SemanticQuery {
    pub fn new(input: SemanticInput) -> Self {
        Self {
            input,
            fields: None,
            dimensions: None,
            vector_field: None,
            weight: 1.0,
        }
    }

    fn accepts(&self, field: &SemanticField, vector: &VectorField, name: &str, fields: Option<&[String]>) -> bool {
        self.fields
            .as_deref()
            .or(fields)
            .is_none_or(|fields| fields.contains(&field.path))
            && self.dimensions.is_none_or(|dims| dims == vector.dimensions)
            && self.vector_field.as_ref().is_none_or(|expected| expected == name)
    }
}

#[derive(Clone, Debug)]
pub struct DocumentBoost {
    pub field: String,
}

#[derive(Clone, Debug)]
pub struct SemanticSearch {
    pub engine: SemanticEngine,
    pub enabled: bool,
    pub fields: Option<Vec<String>>,
    pub multiplier: f64,
    pub candidate_window: usize,
    pub filter: Value,
    pub post_filter: Option<Value>,
    pub document_boost: Option<DocumentBoost>,
    pub collapse_top: usize,
}

impl Default for SemanticSearch {
    fn default() -> Self {
        Self {
            engine: SemanticEngine::default(),
            enabled: true,
            fields: None,
            multiplier: 1.0,
            candidate_window: 10_000,
            filter: dsl::must(vec![dsl::match_all()]),
            post_filter: None,
            document_boost: None,
            collapse_top: 0,
        }
    }
}

#[derive(Default, Debug)]
pub struct SemanticClauses {
    pub knn: Vec<Value>,
    pub query: Vec<Value>,
}

/// Only the semantic clauses appended by this builder get a new window for snapshot iteration.
pub(crate) struct VectorWindow {
    pub has_knn: bool,
    query_clause_count: usize,
    collapse_top: usize,
}

fn knn_window(requested: usize, collapse_top: usize) -> (usize, usize) {
    let k = requested.max(collapse_top.saturating_add(1)).clamp(1, 10_000);
    (k, (k * 10).clamp(1000, 10_000))
}

impl VectorWindow {
    pub(crate) fn for_scan(&self, body: &mut Value, engine: SemanticEngine, chunk: usize) {
        let (k, candidates) = knn_window(chunk, self.collapse_top);
        let resize = |options: &mut Value| {
            options["k"] = json!(k);
            if engine == SemanticEngine::Elasticsearch {
                options["num_candidates"] = json!(candidates);
            }
        };
        if let Some(clauses) = body.get_mut("knn").and_then(Value::as_array_mut) {
            for options in clauses {
                resize(options);
            }
        }
        let mut query = &mut body["query"];
        while query.get("function_score").is_some() {
            query = &mut query["function_score"]["query"];
        }
        if let Some(clauses) = query
            .pointer_mut("/bool/must/1/bool/should")
            .and_then(Value::as_array_mut)
        {
            for clause in clauses.iter_mut().rev().take(self.query_clause_count) {
                if let Some(knn) = clause.get_mut("knn") {
                    match engine {
                        SemanticEngine::Elasticsearch => resize(knn),
                        SemanticEngine::OpenSearch => {
                            if let Some(options) = knn.as_object_mut().and_then(|fields| fields.values_mut().next()) {
                                resize(options);
                            }
                        }
                    }
                }
            }
        }
    }
}

impl SemanticSearch {
    /// Extend a schema-aware keyword request with its semantic inputs.
    pub async fn make_request(
        &self,
        keywords: &crate::search::Search<'_>,
        fields: &[SemanticField],
        inputs: &[SemanticQuery],
        providers: &HashMap<String, &dyn EmbeddingProvider>,
        pools: &mut HashMap<String, VectorPool>,
        facet_only: bool,
    ) -> Result<Value> {
        let body = if facet_only {
            keywords.make_facet_search()
        } else {
            keywords.make_search()
        }
        .map_err(|error| SemanticError::Configuration(error.to_string()))?;
        Ok(self
            .extend_request(body, keywords, fields, inputs, providers, pools, facet_only)
            .await?
            .0)
    }

    pub(crate) async fn extend_request(
        &self,
        mut body: Value,
        keywords: &crate::search::Search<'_>,
        fields: &[SemanticField],
        inputs: &[SemanticQuery],
        providers: &HashMap<String, &dyn EmbeddingProvider>,
        pools: &mut HashMap<String, VectorPool>,
        facet_only: bool,
    ) -> Result<(Value, VectorWindow)> {
        let mut search = self.clone();
        if search.fields.is_none() {
            search.fields.clone_from(&keywords.fields);
        }
        let qualify = |name: &str| keywords.properties.qualified(name).into_owned();
        if let Some(scope) = &mut search.fields {
            for name in scope {
                *name = qualify(name);
            }
        }
        let fields: Vec<_> = fields
            .iter()
            .cloned()
            .map(|mut field| {
                let path = qualify(&field.path);
                if let Some(weight) = keywords
                    .weights
                    .get(&path)
                    .or_else(|| keywords.weights.get(&field.path))
                {
                    field.weight *= weight;
                }
                field.path = path;
                field
            })
            .collect();
        let scoped_inputs;
        let inputs = if keywords.properties.name().is_some() {
            scoped_inputs = inputs
                .iter()
                .cloned()
                .map(|mut input| {
                    if let Some(scope) = &mut input.fields {
                        for name in scope {
                            *name = qualify(name);
                        }
                    }
                    input
                })
                .collect::<Vec<_>>();
            scoped_inputs.as_slice()
        } else {
            inputs
        };

        if search.enabled
            && search.engine == SemanticEngine::Elasticsearch
            && let Some(fields) = body.pointer_mut("/highlight/fields").and_then(Value::as_object_mut)
        {
            for options in fields.values_mut() {
                if options["type"] == "plain" {
                    options["type"] = json!("unified");
                }
            }
        }
        let mut query = &body["query"];
        while let Some(score) = query.get("function_score") {
            if search.document_boost.is_none() {
                search.document_boost = score["script_score"]["script"]["params"]["field"]
                    .as_str()
                    .map(|field| DocumentBoost {
                        field: field.to_owned(),
                    });
            }
            query = &score["query"];
        }
        let Some([filters, alternatives]) = query["bool"]["must"].as_array().map(Vec::as_slice) else {
            return Err(SemanticError::Configuration(
                "Expected a compiled keyword search query.".into(),
            ));
        };
        let keyword_filter = filters["bool"]["filter"][0].clone();
        if search.filter == SemanticSearch::default().filter {
            search.filter = keyword_filter;
        } else {
            search.filter = dsl::boolean(vec![], vec![], vec![], vec![keyword_filter, search.filter]);
        }
        search.post_filter = if facet_only {
            None
        } else {
            search.post_filter.or_else(|| body.get("post_filter").cloned())
        };
        if let Some(size) = body["collapse"]["inner_hits"]["size"].as_u64() {
            search.collapse_top = search.collapse_top.max(size as usize);
        }
        let mut keyword_clauses = alternatives["bool"]["should"].as_array().cloned().unwrap_or_default();
        let clauses = search.prepare(&fields, inputs, providers, pools).await?;
        let vector_requested = inputs
            .iter()
            .any(|query| !matches!(query.input, SemanticInput::Text(_)))
            || !clauses.knn.is_empty()
            || !clauses.query.is_empty();
        if vector_requested && keyword_clauses.as_slice() == [dsl::match_all()] {
            keyword_clauses.clear();
        }
        let has_knn = !clauses.knn.is_empty() || clauses.query.iter().any(|q| q.get("knn").is_some());
        let window = VectorWindow {
            has_knn,
            query_clause_count: clauses.query.len(),
            collapse_top: search.collapse_top,
        };
        search.write_body(&mut body, keyword_clauses, clauses, vector_requested);
        Ok((body, window))
    }

    pub async fn prepare(
        &self,
        fields: &[SemanticField],
        inputs: &[SemanticQuery],
        providers: &HashMap<String, &dyn EmbeddingProvider>,
        pools: &mut HashMap<String, VectorPool>,
    ) -> Result<SemanticClauses> {
        if self.enabled {
            let mut batches: Vec<(&str, Vec<EmbedInput>)> = Vec::new();
            for input in inputs {
                for field in fields {
                    for (vector, name) in field.named_vectors() {
                        if !input.accepts(field, vector, &name, self.fields.as_deref()) {
                            continue;
                        }
                        let name = pool_name(vector);
                        let Some(provider) = providers.get(name) else { continue };
                        let Some(item) = input.input.embedding(vector.dimensions) else {
                            continue;
                        };
                        let pool = pools.entry(name.to_owned()).or_insert_with(|| VectorPool::new(false));
                        if matches!(input.input, SemanticInput::Image(_)) {
                            pool.fetch(*provider, item).await?;
                        } else if let Some((_, items)) = batches.iter_mut().find(|(key, _)| *key == name) {
                            items.push(item);
                        } else {
                            batches.push((name, vec![item]));
                        }
                    }
                }
            }

            for (name, items) in batches {
                pools
                    .get_mut(name)
                    .expect("pool created for batch")
                    .fetch_many(providers[name], &items)
                    .await?;
            }
        }
        self.clauses(fields, inputs, pools)
    }

    pub fn clauses(
        &self,
        fields: &[SemanticField],
        inputs: &[SemanticQuery],
        pools: &HashMap<String, VectorPool>,
    ) -> Result<SemanticClauses> {
        let mut result = SemanticClauses::default();
        if !self.enabled {
            return Ok(result);
        }

        let candidate_filter = self.post_filter.as_ref().map_or_else(
            || self.filter.clone(),
            |facet| dsl::boolean(vec![], vec![], vec![], vec![self.filter.clone(), facet.clone()]),
        );
        let top_level =
            self.engine == SemanticEngine::Elasticsearch && self.document_boost.is_none() && self.collapse_top == 0;

        for input in inputs {
            for field in fields {
                let boost = input.weight * field.weight * self.multiplier;
                if !boost.is_finite() {
                    return Err(SemanticError::Configuration("Semantic weight must be finite.".into()));
                }
                for (vector, name) in field.named_vectors() {
                    if !input.accepts(field, vector, &name, self.fields.as_deref()) {
                        continue;
                    }
                    let caller_vector = matches!(&input.input, SemanticInput::Vector(_));
                    let query = match &input.input {
                        SemanticInput::Vector(raw) => Some(raw.as_slice()),
                        _ => input
                            .input
                            .embedding(vector.dimensions)
                            .and_then(|item| pools.get(pool_name(vector))?.get(&item)),
                    };
                    let Some(query) = query.filter(|query| {
                        query.len() == vector.dimensions
                            && !query.is_empty()
                            && query.iter().all(|coordinate| coordinate.is_finite())
                    }) else {
                        continue;
                    };

                    let similarity = vector.effective_similarity(&field.kind);
                    let query = if vector.normalize
                        && (!caller_vector || similarity == Similarity::DotProduct)
                        && !is_normalized(query, 0.0001)
                    {
                        normalize(query)
                    } else {
                        query.to_vec()
                    };
                    let path = format!("_embeddings.{}.{name}", field.path);
                    let mut clause =
                        self.vector_clause(field, vector, &path, json!(query), &candidate_filter, boost)?;
                    if top_level && vector.strategy() != Strategy::ScriptScore {
                        result.knn.push(clause["knn"].take());
                    } else {
                        result.query.push(clause);
                    }
                }
            }
        }
        Ok(result)
    }

    pub(crate) fn vector_clause(
        &self,
        field: &SemanticField,
        vector: &VectorField,
        path: &str,
        operand: Value,
        filter: &Value,
        boost: f64,
    ) -> Result<Value> {
        vector.validate_engine(self.engine)?;
        if vector.strategy() == Strategy::ScriptScore {
            return Ok(exact_query(
                self.engine,
                path,
                operand,
                vector.effective_similarity(&field.kind),
                vector.normalize && vector.boosted_by.is_none(),
                boost,
            ));
        }
        let (k, candidates) = knn_window(self.candidate_window, self.collapse_top);
        Ok(dsl::knn(self.engine, path, operand, k, candidates, filter, boost))
    }

    /// Build the main query with keyword clauses supplied by the text search.
    /// For an image or explicit vector request, pass an empty keyword list.
    pub fn write_body(
        &self,
        body: &mut Value,
        mut keyword_clauses: Vec<Value>,
        clauses: SemanticClauses,
        vector_requested: bool,
    ) {
        if keyword_clauses.is_empty() && vector_requested {
            keyword_clauses.push(dsl::match_none());
        }
        keyword_clauses.extend(clauses.query);
        let mut query = dsl::must(vec![
            dsl::boolean(vec![], vec![], vec![], vec![self.filter.clone()]),
            dsl::should(keyword_clauses),
        ]);
        if let Some(boost) = &self.document_boost {
            query = dsl::function_score(
                query,
                "doc.containsKey(params.field) && doc[params.field].size() > 0 ? doc[params.field].value : 1",
                json!({"field": boost.field}),
                "multiply",
            );
        }
        if self.collapse_top > 0 && clauses.knn.is_empty() {
            if let Some(min_score) = body
                .get("min_score")
                .filter(|score| score.as_f64().is_some_and(|score| score > 0.0))
            {
                query = json!({"function_score": {"query": query, "boost": 1, "boost_mode": "multiply", "min_score": min_score}});
            }
        }
        body["query"] = query;
        if let Some(post_filter) = &self.post_filter {
            body["post_filter"] = post_filter.clone();
        }
        if clauses.knn.is_empty() {
            body.as_object_mut().expect("query body is an object").remove("knn");
        } else {
            body["knn"] = json!(clauses.knn);
        }
    }
}

fn pool_name(vector: &VectorField) -> &str {
    vector
        .search_api
        .as_deref()
        .or(vector.api.as_deref())
        .unwrap_or("default")
}

fn exact_query(
    engine: SemanticEngine,
    path: &str,
    vector: Value,
    similarity: Similarity,
    normalized: bool,
    boost: f64,
) -> Value {
    let field = format!("{path}.vector");
    let (source, params) = match engine {
        SemanticEngine::Elasticsearch => {
            let escaped = field.replace('\\', "\\\\").replace('\'', "\\'");
            let dot_product = format!("dotProduct(params.query_vector, '{escaped}')");
            let source = match similarity {
                Similarity::Cosine => {
                    format!("Math.max(0.0, cosineSimilarity(params.query_vector, '{escaped}') + 1.0)")
                }
                Similarity::Euclidean => format!("1 / (1 + l2norm(params.query_vector, '{escaped}'))"),
                Similarity::DotProduct if normalized => format!("Math.max(0.0, {dot_product} + 1.0)"),
                _ => format!("double value = {dot_product}; return value < 0 ? 1 / (1 + -value) : value + 1;"),
            };
            (source, json!({"query_vector": vector}))
        }
        SemanticEngine::OpenSearch => {
            let source = match similarity {
                Similarity::Cosine => {
                    "Math.max(0.0, cosineSimilarity(params.query_vector, doc[params.field]) + 1.0)".to_owned()
                }
                Similarity::Euclidean => {
                    "1 / (1 + Math.sqrt(l2Squared(params.query_vector, doc[params.field])))".to_owned()
                }
                _ => {
                    let script = "float[] vector = doc[params.field].value;\ndouble product = 0;\nfor (int i = 0; i < vector.length; i++) {\n    product += vector[i] * params.query_vector[i];\n}";
                    let score = if similarity == Similarity::DotProduct && normalized {
                        "Math.max(0.0, product + 1)"
                    } else {
                        "product < 0 ? 1 / (1 - product) : product + 1"
                    };
                    format!("{script}\nreturn {score};")
                }
            };
            (source, json!({"query_vector": vector, "field": field}))
        }
    };
    let mut clause = dsl::nested(
        path,
        dsl::function_score(dsl::exists(&field), &source, params, "multiply"),
    );
    clause["nested"]["boost"] = json!(boost);
    clause
}

pub(super) fn vector_groups(value: &Value) -> Vec<Vec<f64>> {
    if let Some(values) = value.as_array().filter(|list| !list.is_empty()) {
        if let Some(vector) = values.iter().map(Value::as_f64).collect::<Option<Vec<_>>>() {
            return vec![vector];
        }
        return values.iter().flat_map(vector_groups).collect();
    }
    if let Some(vector) = value.get("vector") {
        return vector_groups(vector);
    }
    value
        .as_object()
        .into_iter()
        .flat_map(|map| map.values())
        .flat_map(vector_groups)
        .collect()
}
