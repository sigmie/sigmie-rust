use std::sync::Mutex;

use sigmie::{
    semantic::{EmbedInput, EmbeddingMode, EmbeddingProvider, ImageSource, ProviderFuture, Ranking, RerankProvider, fetch_image},
    vector::normalize,
};

fn words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

fn crc32(text: &str) -> usize {
    let mut crc = u32::MAX;
    for byte in text.bytes() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    (!crc) as usize
}

pub(super) fn vector(text: &str, dimensions: usize) -> Vec<f64> {
    let dimensions = dimensions.max(1);
    let mut vector = vec![0.001; dimensions];
    let tokens = words(text);
    for token in &tokens {
        vector[crc32(token) % dimensions] += 0.25;
    }
    let semantic_groups = [
        "accountant accounting financial finance ledger tax audit bookkeeping gaap quickbooks xero reconciliation",
        "sales selling quota revenue pipeline client prospect crm contract saas acquisition retention",
        "trainer training coach fitness workshop onboarding instructional learning wellness certification",
        "woman lady queen princess female royal crown monarch regal chess",
        "king man male",
        "web framework php laravel django python development",
        "javascript react library interfaces",
        "pirate pirates ship sailing ocean sea adventure treasure caribbean",
        "car vehicle automobile racing ferrari speed sedan",
        "basketball basket orange",
        "tennis green",
        "beach vacation puzzle",
        "motorcycle bike wheels",
        "red",
        "blue",
    ];
    for (i, group) in semantic_groups.iter().enumerate() {
        for term in group.split_whitespace() {
            if tokens.iter().any(|token| token == term) {
                vector[i % dimensions] += 4.0;
            }
        }
    }
    normalize(&vector)
}

fn decoded_filename(url: &str) -> String {
    let url = reqwest::Url::parse(url).unwrap();
    let filename = url.path().rsplit('/').next().unwrap_or_default();
    let mut bytes = filename.as_bytes().iter();
    let mut decoded = vec![];
    while let Some(&byte) = bytes.next() {
        if byte == b'%' {
            let high = (*bytes.next().unwrap() as char).to_digit(16).unwrap() as u8;
            let low = (*bytes.next().unwrap() as char).to_digit(16).unwrap() as u8;
            decoded.push(high * 16 + low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded)
        .unwrap()
        .replace(['-', '_', '.'], " ")
}

#[derive(Debug)]
pub(super) struct EmbeddingCall {
    pub(super) mode: EmbeddingMode,
    pub(super) inputs: Vec<EmbedInput>,
    pub(super) images: Vec<bool>,
    pub(super) batch: bool,
}

pub(super) struct FakeEmbeddings {
    default_width: usize,
    batch_limit: usize,
    clip: bool,
    pub(super) calls: Mutex<Vec<EmbeddingCall>>,
}
impl FakeEmbeddings {
    pub(super) fn new(default_width: usize, batch_limit: usize, clip: bool) -> Self {
        Self {
            default_width,
            batch_limit,
            clip,
            calls: Mutex::new(vec![]),
        }
    }

    async fn run(
        &self,
        inputs: &[EmbedInput],
        mode: EmbeddingMode,
        batch: bool,
    ) -> sigmie::semantic::Result<Vec<Vec<f64>>> {
        assert!(inputs.len() <= self.batch_limit);
        let sources: Vec<_> = inputs
            .iter()
            .map(|input| {
                if self.clip {
                    ImageSource::detect(&input.text)
                } else {
                    ImageSource::Text(&input.text)
                }
            })
            .collect();
        self.calls.lock().unwrap().push(EmbeddingCall {
            mode,
            inputs: inputs.to_vec(),
            images: sources.iter().map(ImageSource::is_image).collect(),
            batch,
        });

        let mut embeddings = vec![];
        for (input, source) in inputs.iter().zip(sources) {
            let text = match source {
                ImageSource::Url(url) => decoded_filename(url),
                ImageSource::File(_) | ImageSource::Encoded { .. } => {
                    let bytes = fetch_image(&input.text).await?;
                    let hash = ring::digest::digest(&ring::digest::SHA256, &bytes);
                    match &hash.as_ref()[..8] {
                        [0xe8, 0xef, 0xb9, 0xce, 0xa1, 0x5e, 0xb8, 0x19] => {
                            "basketball orange basket".into()
                        }
                        [0x15, 0xf8, 0x73, 0x87, 0x24, 0xbe, 0x87, 0x93] => "tennis green".into(),
                        _ => "data image".into(),
                    }
                }
                ImageSource::Text(text) => text.to_owned(),
            };
            embeddings.push(vector(
                &text,
                input.dimensions.unwrap_or(self.default_width),
            ));
        }
        Ok(embeddings)
    }
}
impl EmbeddingProvider for FakeEmbeddings {
    fn max_batch_size(&self) -> usize {
        self.batch_limit
    }

    fn embed<'a>(
        &'a self,
        input: &'a EmbedInput,
        mode: EmbeddingMode,
    ) -> ProviderFuture<'a, Vec<f64>> {
        Box::pin(async move {
            Ok(self
                .run(std::slice::from_ref(input), mode, false)
                .await?
                .remove(0))
        })
    }

    fn embed_batch<'a>(
        &'a self,
        inputs: &'a [EmbedInput],
        mode: EmbeddingMode,
    ) -> ProviderFuture<'a, Vec<Vec<f64>>> {
        Box::pin(self.run(inputs, mode, true))
    }
}

#[derive(Default)]
pub(super) struct FakeReranker(pub(super) Mutex<Vec<(Vec<String>, String, Option<usize>)>>);
impl RerankProvider for FakeReranker {
    fn rerank<'a>(
        &'a self,
        documents: &'a [String],
        query: &'a str,
        top_k: Option<usize>,
    ) -> ProviderFuture<'a, Vec<Ranking>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap()
                .push((documents.to_vec(), query.into(), top_k));
            if documents.is_empty() || top_k == Some(0) {
                return Ok(vec![]);
            }
            let tokens = words(query);
            let mut ranked: Vec<_> = documents
                .iter()
                .enumerate()
                .map(|(index, document)| {
                    let words = words(document);
                    let overlap =
                        tokens.iter().filter(|token| words.contains(token)).count() as f64;
                    let length = words.len() as f64;
                    Ranking {
                        index,
                        score: (overlap + length / (1000. + length)) / (tokens.len() as f64 + 1.),
                    }
                })
                .collect();
            ranked.sort_by(|a, b| b.score.total_cmp(&a.score));
            if let Some(top_k) = top_k {
                ranked.truncate(top_k);
            }
            Ok(ranked)
        })
    }
}
