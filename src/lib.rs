//! Search Elasticsearch and OpenSearch with the same field definitions you use to index documents.
//!
//! Start with [`Sigmie`] to share a client and embedding providers across named indexes.
//! Each [`SigmieIndex`] uses its fields to validate writes and build queries. This catalog
//! builds a filtered keyword request locally:
//!
//! ```
//! use sigmie::{Sigmie, engine::{Client, Engine}, search::{Field, Properties}};
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let app = Sigmie::new(Client::new("http://localhost:9200", Engine::Elasticsearch)?);
//! let fields = Properties::new([Field::text("title"), Field::keyword("brand")]);
//! let catalog = app.index("products", fields)?;
//! let search = catalog.search("Trail").filter("brand:Summit");
//! let request = search.request().await?;
//!
//! assert!(request.errors.is_empty());
//! assert_eq!(request.value["size"], 20);
//! # Ok(())
//! # }
//! ```
//!
//! Call `get().await` on the same search to read [hits](engine::Hit), then use
//! [`engine::Hit::deserialize`] to read a model from its source. Use [`engine::Document::from_model`]
//! to prepare models for writes through [`SigmieIndex::collect`]. The separately importable
//! [`collection::Collection`] groups and transforms values in memory.
//!
//! [`semantic`] supplies embedding and reranking providers, including image inputs.
//! [`SigmieIndex::analytics`] builds dashboards and [`SigmieIndex::tools`] exposes
//! scoped search tools. [`engine::Client`] accepts native requests for direct engine access.

pub mod ai;
pub mod analytics;
pub mod collection;
pub mod context;
pub mod engine;
pub mod search;
pub mod semantic;
pub mod testing;
pub mod vector;

mod index;
mod php_json;
mod source;

pub use index::{Provider, ProviderRegistry, Sigmie, SigmieIndex};
