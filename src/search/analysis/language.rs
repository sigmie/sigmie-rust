use super::AnalyzerPipeline;
use serde_json::{Value, json};

/// Language recorded in the index mapping metadata.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Language {
    English,
    German,
    Greek,
}

impl Language {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::English => "english",
            Self::German => "german",
            Self::Greek => "greek",
        }
    }
}

/// Named language filters available on both index and field analyzers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LanguageFilter {
    EnglishLightStemmer,
    EnglishLovinsStemmer,
    EnglishLowercase,
    EnglishMinimalStemmer,
    EnglishPorter2Stemmer,
    EnglishPossessiveStemmer,
    EnglishStemmer,
    EnglishStopwords,
    GermanLightStemmer,
    GermanLowercase,
    GermanMinimalStemmer,
    GermanNormalize,
    GermanStemmer,
    GermanStemmer2,
    GermanStopwords,
    GreekLowercase,
    GreekStemmer,
    GreekStopwords,
}

impl LanguageFilter {
    pub(super) fn legacy_autocomplete(name: &str) -> Option<Self> {
        Some(match name.strip_prefix("autocomplete_")? {
            "english_stemmer" => Self::EnglishStemmer,
            "english_stopwords" => Self::EnglishStopwords,
            "english_lowercase" => Self::EnglishLowercase,
            "german_normalization" => Self::GermanNormalize,
            "german_light_stemmer" => Self::GermanLightStemmer,
            "german_stopwords" => Self::GermanStopwords,
            "german_lowercase" => Self::GermanLowercase,
            "greek_stemmer" => Self::GreekStemmer,
            "greek_stopwords" => Self::GreekStopwords,
            "greek_lowercase" => Self::GreekLowercase,
            _ => return None,
        })
    }

    pub(super) fn definition(self) -> (&'static str, Value) {
        match self {
            Self::EnglishLightStemmer => (
                "english_stemmer_light",
                json!({"language": "light_english", "type": "stemmer"}),
            ),
            Self::EnglishLovinsStemmer => (
                "english_stemmer_lovins",
                json!({"language": "lovins", "type": "stemmer"}),
            ),
            Self::EnglishLowercase => ("english_lowercase", json!({"type": "lowercase"})),
            Self::EnglishMinimalStemmer => (
                "english_stemmer_minimal",
                json!({"language": "minimal_english", "type": "stemmer"}),
            ),
            Self::EnglishPorter2Stemmer => (
                "english_stemmer_porter_2",
                json!({"language": "porter2", "type": "stemmer"}),
            ),
            Self::EnglishPossessiveStemmer => (
                "english_stemmer_possessive",
                json!({"language": "possessive_english", "type": "stemmer"}),
            ),
            Self::EnglishStemmer => ("english_stemmer", json!({"language": "english", "type": "stemmer"})),
            Self::EnglishStopwords => ("english_stopwords", json!({"stopwords": "_english_", "type": "stop"})),
            Self::GermanLightStemmer => (
                "german_stemmer_light",
                json!({"language": "light_german", "type": "stemmer"}),
            ),
            Self::GermanLowercase => ("german_lowercase", json!({"type": "lowercase"})),
            Self::GermanMinimalStemmer => (
                "german_stemmer_minimal",
                json!({"language": "minimal_german", "type": "stemmer"}),
            ),
            Self::GermanNormalize => ("german_normalization", json!({"type": "german_normalization"})),
            Self::GermanStemmer => ("german_stemmer", json!({"language": "german", "type": "stemmer"})),
            Self::GermanStemmer2 => ("german_stemmer_2", json!({"language": "german2", "type": "stemmer"})),
            Self::GermanStopwords => ("german_stopwords", json!({"stopwords": "_german_", "type": "stop"})),
            Self::GreekLowercase => ("greek_lowercase", json!({"language": "greek", "type": "lowercase"})),
            Self::GreekStemmer => ("greek_stemmer", json!({"language": "greek", "type": "stemmer"})),
            Self::GreekStopwords => ("greek_stopwords", json!({"stopwords": "_greek_", "type": "stop"})),
        }
    }
}

impl AnalyzerPipeline<'_> {
    /// Append the preset, optionally registering it under a custom name.
    pub fn language_filter(&mut self, filter: LanguageFilter, name: Option<&str>) -> Result<&mut Self, String> {
        let (default_name, settings) = filter.definition();
        self.token_filter(name.unwrap_or(default_name), settings)
    }
}
