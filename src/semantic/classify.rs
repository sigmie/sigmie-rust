use super::{EmbedInput, EmbeddingMode, EmbeddingProvider, Result, SemanticError, provider::checked_batch};
use crate::vector::{average, cosine_similarity};

#[derive(Clone, Debug)]
pub struct Example {
    pub label: String,
    pub text: String,
}

impl Example {
    pub fn new(label: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            text: text.into(),
        }
    }
}

#[derive(Default)]
pub struct Classification {
    input: Option<String>,
    labels: Option<Vec<String>>,
    examples: Vec<Example>,
}

#[derive(Debug, PartialEq)]
pub struct ClassificationResult {
    pub label: String,
    pub confidence: f64,
    pub scores: Vec<(String, f64)>,
}

impl ClassificationResult {
    pub fn score(&self, label: &str) -> Option<f64> {
        self.scores
            .iter()
            .find(|(key, _)| key == label)
            .map(|(_, score)| *score)
    }
}

impl Classification {
    pub fn input(&mut self, input: impl Into<String>) -> &mut Self {
        self.input = Some(input.into());
        self
    }

    pub fn labels(&mut self, labels: impl IntoIterator<Item = impl Into<String>>) -> &mut Self {
        self.labels = Some(labels.into_iter().map(Into::into).collect());
        self
    }

    pub fn examples(&mut self, examples: impl IntoIterator<Item = Example>) -> &mut Self {
        self.examples = examples.into_iter().collect();
        self
    }

    pub async fn classify(&self, provider: &dyn EmbeddingProvider) -> Result<ClassificationResult> {
        let input = self
            .input
            .as_ref()
            .ok_or_else(|| SemanticError::Configuration("Classification requires input.".into()))?;
        let mut groups: Vec<(&str, Vec<EmbedInput>)> = Vec::new();
        for example in &self.examples {
            if self
                .labels
                .as_ref()
                .is_some_and(|labels| !labels.contains(&example.label))
            {
                continue;
            }

            let item = EmbedInput::new(&example.text, None);
            if let Some((_, texts)) = groups.iter_mut().find(|(label, _)| *label == example.label) {
                texts.push(item);
            } else {
                groups.push((&example.label, vec![item]));
            }
        }

        if groups.is_empty() {
            return Err(SemanticError::Configuration(
                "Classification requires at least one example with an eligible label.".into(),
            ));
        }

        let mut centroids = Vec::with_capacity(groups.len());
        let mut expected_dims: Option<usize> = None;
        for (label, texts) in groups {
            let mut vectors = Vec::new();
            for batch in texts.chunks(provider.max_batch_size().max(1)) {
                vectors.extend(checked_batch(provider, batch, EmbeddingMode::Document).await?);
            }
            let samples: Vec<_> = vectors.iter().map(Vec::as_slice).collect();
            let centroid = average(&samples)?;
            let dims = centroid.len();
            if let Some(expected) = expected_dims {
                if dims != expected {
                    return Err(crate::vector::DimensionMismatch.into());
                }
            } else {
                expected_dims = Some(dims);
            }
            centroids.push((label.to_owned(), centroid));
        }

        let expected = expected_dims.expect("at least one eligible label group");
        let query = provider
            .embed(&EmbedInput::new(input, Some(expected)), EmbeddingMode::Document)
            .await?;
        if query.len() != expected {
            return Err(crate::vector::DimensionMismatch.into());
        }
        if query.iter().any(|coordinate| !coordinate.is_finite()) {
            return Err(SemanticError::InvalidResponse(
                "The embedding provider returned missing or invalid vectors.".into(),
            ));
        }
        let mut scores: Vec<_> = centroids
            .into_iter()
            .map(|(label, centroid)| (label, cosine_similarity(&query, &centroid)))
            .collect();
        scores.sort_by(|(_, a), (_, b)| b.total_cmp(a));

        Ok(ClassificationResult {
            label: scores[0].0.clone(),
            confidence: scores[0].1,
            scores,
        })
    }
}
