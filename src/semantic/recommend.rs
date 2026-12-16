use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use super::{
    Result, SemanticEngine, SemanticError, SemanticField, SemanticInput, SemanticQuery, SemanticSearch,
    query::vector_groups, source_values,
};
use crate::engine::{Client, MultiSearchRequest, SourceFilter};
use crate::search::{Properties, parse_filter, query as dsl};
use crate::vector::{centroid, cosine_similarity};

type VectorSpaces = BTreeMap<String, Vec<Vec<f64>>>;
type DimensionSpaces = BTreeMap<(String, usize), Vec<Vec<f64>>>;

pub fn document_vectors(hit: &Value, field: &str) -> VectorSpaces {
    let source = &hit["_source"]["_embeddings"];
    let Some(stored) = source_values(source, field).into_iter().next() else {
        return BTreeMap::new();
    };
    if stored.is_array() || stored.get("vector").is_some() {
        let vectors = vector_groups(stored);
        return if vectors.is_empty() {
            BTreeMap::new()
        } else {
            BTreeMap::from([(String::new(), vectors)])
        };
    }
    stored
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| {
            let vectors = vector_groups(value);
            (!vectors.is_empty()).then_some((name.clone(), vectors))
        })
        .collect()
}

pub fn reciprocal_rank_fusion(
    ranked_lists: &[Vec<Value>],
    weights: &[f64],
    rank_constant: usize,
    top_k: usize,
) -> Vec<Value> {
    let mut positions = HashMap::new();
    let mut scores: Vec<(&Value, f64)> = Vec::new();
    for (list, hits) in ranked_lists.iter().enumerate() {
        let weight = weights.get(list).copied().unwrap_or(1.0);
        for (rank, hit) in hits.iter().enumerate() {
            let id = match &hit["_id"] {
                Value::String(id) if !id.is_empty() => id.clone(),
                Value::Number(id) => id.to_string(),
                _ => continue,
            };
            let identity = (hit["_index"].as_str(), id);
            let position = *positions.entry(identity).or_insert_with(|| {
                scores.push((hit, 0.0));
                scores.len() - 1
            });
            scores[position].1 += weight / (rank_constant as f64 + rank as f64 + 1.0);
        }
    }

    scores.sort_by(|(_, a), (_, b)| b.total_cmp(a));
    scores
        .into_iter()
        .take(top_k)
        .map(|(hit, score)| {
            let mut hit = hit.clone();
            hit["_score"] = json!(score);
            hit
        })
        .collect()
}

pub fn diversify(hits: &[Value], seeds: &[Value], field: &str, top_k: usize, lambda: f64) -> Result<Vec<Value>> {
    let mut samples = DimensionSpaces::new();
    for seed in seeds {
        for (space, vectors) in document_vectors(seed, field) {
            for vector in vectors {
                samples.entry((space.clone(), vector.len())).or_default().push(vector);
            }
        }
    }
    if samples.is_empty() || field.is_empty() {
        return Ok(hits.iter().take(top_k).cloned().collect());
    }

    let centroids = samples
        .into_iter()
        .map(|(space, vectors)| {
            let data: Vec<_> = vectors.iter().map(Vec::as_slice).collect();
            Ok((space, vec![centroid(&data)?]))
        })
        .collect::<Result<DimensionSpaces>>()?;
    let mut selected_vectors = DimensionSpaces::new();
    let mut selected = Vec::new();
    let mut remaining: Vec<_> = hits
        .iter()
        .map(|hit| {
            let vectors = document_vectors(hit, field);
            let relevance = maximum_similarity(&vectors, &centroids);
            (hit, vectors, relevance)
        })
        .collect();

    while selected.len() < top_k && !remaining.is_empty() {
        let best = remaining
            .iter()
            .enumerate()
            .fold(None, |best, (index, (_, vectors, relevance))| {
                let Some(relevance) = relevance else { return best };
                let redundancy = maximum_similarity(vectors, &selected_vectors).unwrap_or(0.0);
                let score = lambda * relevance - (1.0 - lambda) * redundancy;
                if best.is_none_or(|(_, previous)| score > previous) {
                    Some((index, score))
                } else {
                    best
                }
            });

        let Some((index, _)) = best else {
            selected.extend(
                remaining
                    .into_iter()
                    .take(top_k - selected.len())
                    .map(|(hit, _, _)| hit.clone()),
            );
            break;
        };
        let (hit, vectors, _) = remaining.remove(index);
        selected.push(hit.clone());
        for (space, vectors) in vectors {
            for vector in vectors {
                selected_vectors
                    .entry((space.clone(), vector.len()))
                    .or_default()
                    .push(vector);
            }
        }
    }
    Ok(selected)
}

fn maximum_similarity(left: &VectorSpaces, right: &DimensionSpaces) -> Option<f64> {
    let mut best = None;
    for (space, vectors) in left {
        for vector in vectors {
            if let Some(matches) = right.get(&(space.clone(), vector.len())) {
                for other in matches {
                    let score = cosine_similarity(vector, other);
                    best = Some(best.map_or(score, |previous: f64| previous.max(score)));
                }
            }
        }
    }
    best
}

#[derive(Clone, Debug)]
pub struct Recommendation {
    pub fields: Vec<(String, f64)>,
    pub seed_ids: Vec<String>,
    pub top_k: usize,
    pub rank_constant: usize,
    pub rank_window: Option<usize>,
    pub mmr_lambda: Option<f64>,
    pub filter: Value,
}

impl Default for Recommendation {
    fn default() -> Self {
        Self {
            fields: Vec::new(),
            seed_ids: Vec::new(),
            top_k: 10,
            rank_constant: 60,
            rank_window: None,
            mmr_lambda: None,
            filter: dsl::must(vec![dsl::match_all()]),
        }
    }
}

impl Recommendation {
    /// Limit candidates with the index's search filter syntax. Invalid filters return an error.
    pub fn with_filter(mut self, properties: &Properties, expression: &str) -> Result<Self> {
        self.filter = parse_filter(properties, expression)
            .and_then(|parsed| parsed.strict())
            .map_err(SemanticError::Configuration)?;
        Ok(self)
    }

    pub fn make(&self, engine: SemanticEngine, fields: &[SemanticField], seeds: &[Value]) -> Result<Value> {
        Ok(self
            .search(engine, fields, seeds, self.top_k)?
            .unwrap_or_else(|| json!({"query": dsl::match_none(), "size": self.top_k})))
    }

    pub fn seed_searches(
        &self,
        engine: SemanticEngine,
        fields: &[SemanticField],
        seeds: &[Value],
    ) -> Result<Vec<Value>> {
        let window = self
            .rank_window
            .unwrap_or_else(|| self.top_k.saturating_mul(10).min(10_000));
        if window == 0 {
            return Ok(vec![]);
        }
        let mut searches = Vec::new();
        for seed in seeds {
            if let Some(search) = self.search(engine, fields, std::slice::from_ref(seed), window)? {
                searches.push(search);
            }
        }
        Ok(searches)
    }

    fn search(
        &self,
        engine: SemanticEngine,
        fields: &[SemanticField],
        seeds: &[Value],
        size: usize,
    ) -> Result<Option<Value>> {
        let mut inputs = Vec::new();
        for seed in seeds {
            for (name, weight) in &self.fields {
                let Some(field) = fields.iter().find(|field| field.path == *name) else {
                    continue;
                };
                for (space, vectors) in document_vectors(seed, name) {
                    for vector in vectors {
                        let dimensions = Some(vector.len());
                        inputs.push(SemanticQuery {
                            input: SemanticInput::Vector(vector),
                            fields: Some(vec![name.clone()]),
                            dimensions,
                            vector_field: (field.vectors.len() > 1).then(|| space.clone()),
                            weight: *weight,
                        });
                    }
                }
            }
        }
        if inputs.is_empty() {
            return Ok(None);
        }

        let exclusion = dsl::boolean(
            vec![],
            vec![],
            vec![dsl::ids(self.seed_ids.iter().map(|id| json!(id)).collect())],
            vec![],
        );
        let filter = dsl::boolean(vec![], vec![], vec![], vec![self.filter.clone(), exclusion]);
        let search = SemanticSearch {
            engine,
            filter,
            ..Default::default()
        };
        let clauses = search.clauses(fields, &inputs, &HashMap::new())?;
        let mut body = json!({"size": size, "from": 0, "track_total_hits": true});
        if self.mmr_lambda.is_none() {
            body["_source"] = json!({"excludes": ["_embeddings"]});
        }
        search.write_body(&mut body, vec![], clauses, true);
        Ok(Some(body))
    }

    pub fn rank(&self, seed_results: &[Vec<Value>], seeds: &[Value]) -> Result<Vec<Value>> {
        let mut ranked = if let Some(lambda) = self.mmr_lambda {
            let pool = reciprocal_rank_fusion(seed_results, &[], self.rank_constant, self.top_k.saturating_mul(10));
            let mut field_results = Vec::new();
            let mut weights = Vec::new();
            for (field, weight) in &self.fields {
                if seeds.iter().all(|seed| document_vectors(seed, field).is_empty()) {
                    continue;
                }
                field_results.push(diversify(&pool, seeds, field, self.top_k.saturating_mul(2), lambda)?);
                weights.push(*weight);
            }
            if field_results.is_empty() {
                pool.into_iter().take(self.top_k).collect()
            } else {
                reciprocal_rank_fusion(&field_results, &weights, self.rank_constant, self.top_k)
            }
        } else {
            reciprocal_rank_fusion(seed_results, &[], self.rank_constant, self.top_k)
        };

        for hit in &mut ranked {
            if let Some(source) = hit.get_mut("_source").and_then(Value::as_object_mut) {
                source.remove("_embeddings");
            }
        }
        Ok(ranked)
    }

    pub async fn hits(&self, client: &Client, index: &str, fields: &[SemanticField]) -> Result<Vec<Value>> {
        if self.rank_window == Some(0) || self.top_k == 0 {
            return Ok(vec![]);
        }
        let ids: Vec<_> = self.seed_ids.iter().map(String::as_str).collect();
        let docs = client.get_documents(index, &ids, &SourceFilter::default()).await?;
        let seeds: Vec<_> = docs
            .iter()
            .map(|doc| json!({"_id": doc.id, "_index": doc.index, "_source": doc.source}))
            .collect();
        let requests: Vec<_> = self
            .seed_searches(client.engine(), fields, &seeds)?
            .into_iter()
            .map(|body| MultiSearchRequest::new(index, body))
            .collect();
        let responses = client.multi_search(&requests).await?;
        let grouped: Vec<_> = responses
            .iter()
            .map(|response| Ok(response.hits()?.into_iter().map(|hit| hit.raw).collect()))
            .collect::<Result<_>>()?;
        self.rank(&grouped, &seeds)
    }
}
