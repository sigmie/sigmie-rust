//! Laravel Rust's search driver for Elasticsearch and OpenSearch.

mod engine;
mod error;
mod query;

use std::fmt;
use std::str::FromStr;

use laravel::config::search::{EngineConfig, Search};
use laravel::config::{Config, DriverSettings, Env, Section};
use laravel::container::Registrar;
use laravel::foundation::ServiceProvider;
use sigmie::{Sigmie, engine::Client};

pub use engine::SigmieEngine;
pub use error::SearchError;

/// The service that hosts the model indexes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Backend {
    #[default]
    Elasticsearch,
    OpenSearch,
}

impl FromStr for Backend {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "elasticsearch" => Ok(Self::Elasticsearch),
            "opensearch" => Ok(Self::OpenSearch),
            _ => Err("expected elasticsearch or opensearch"),
        }
    }
}

/// The connection shared by Laravel's search driver and the injectable Sigmie facade.
#[derive(Clone, Section)]
pub struct SigmieSettings {
    /// HTTP or HTTPS endpoint of the search backend.
    #[env("SIGMIE_ENDPOINT", default = "http://localhost:9200")]
    pub endpoint: String,
    /// Selects Elasticsearch or OpenSearch when building queries and mappings.
    #[env("SIGMIE_BACKEND")]
    pub backend: Backend,
}

impl SigmieSettings {
    pub fn new(endpoint: impl Into<String>, backend: Backend) -> Self {
        Self {
            endpoint: endpoint.into(),
            backend,
        }
    }

    fn configured(config: &Config) -> laravel::Result<&Self> {
        if let EngineConfig::Custom(engine) = &config.section::<Search>().engine
            && engine.driver.eq_ignore_ascii_case("sigmie")
            && engine.settings.is_some()
        {
            return DriverSettings::downcast(engine.settings.as_ref(), "search engine `sigmie`");
        }
        Ok(config.section::<Self>())
    }
}

impl fmt::Debug for SigmieSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SigmieSettings")
            .field("backend", &self.backend)
            .finish_non_exhaustive()
    }
}

/// Adds the shared `Sigmie` service and the `sigmie` search driver to the application.
pub struct SigmieServiceProvider;

impl ServiceProvider for SigmieServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.set(SigmieSettings::from_env(env));
    }

    fn register(&self, app: &mut Registrar) {
        app.singleton(|app| async move {
            let settings = SigmieSettings::configured(app.config())?;
            let backend = match settings.backend {
                Backend::Elasticsearch => sigmie::engine::Engine::Elasticsearch,
                Backend::OpenSearch => sigmie::engine::Engine::OpenSearch,
            };
            Ok(Sigmie::new(Client::new(&settings.endpoint, backend)?))
        });
        app.search().extend("sigmie", |app, _| async move {
            Ok(SigmieEngine::new(app.resolve::<Sigmie>().await?))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_driver_settings_override_the_provider_section() {
        let env = Env::from_iter([
            ("SIGMIE_BACKEND", "opensearch"),
            ("SIGMIE_ENDPOINT", "http://search:9200"),
        ]);
        let mut config = Config::default();
        SigmieServiceProvider.config(&mut config, &env);
        config.set(Search::default());
        let section = SigmieSettings::configured(&config).unwrap();
        assert_eq!(section.endpoint, "http://search:9200");
        assert_eq!(section.backend, Backend::OpenSearch);

        let engine =
            EngineConfig::custom("sigmie").settings(SigmieSettings::new("http://es:9200", Backend::Elasticsearch));
        config.set(Search {
            engine: engine.into(),
            ..Search::default()
        });
        let override_settings = SigmieSettings::configured(&config).unwrap();
        assert_eq!(override_settings.endpoint, "http://es:9200");
        assert_eq!(override_settings.backend, Backend::Elasticsearch);

        config.set(Search {
            engine: EngineConfig::custom("sigmie").settings(false).into(),
            ..Search::default()
        });
        assert!(SigmieSettings::configured(&config).is_err());
    }
}
