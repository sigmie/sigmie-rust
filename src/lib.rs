//! Sigmie search for Elasticsearch and OpenSearch.
pub mod vector;
pub mod engine;
pub mod semantic;
pub mod search;
pub mod analytics;
mod source;
pub mod context;

pub mod collection;
mod index;
pub use index::{Provider, Sigmie, SigmieIndex};

pub mod ai;

pub mod testing;
