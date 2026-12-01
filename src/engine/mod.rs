//! Async execution of Elasticsearch and OpenSearch requests.

mod collection;
mod document;
mod index;
mod pit;
mod resources;
mod response;
mod transport;

pub use collection::{Collection, Refresh};
pub use document::{BulkItem, BulkOperation, BulkResponse, Document, Revision, SourceFilter};
pub use index::AliasAction;
pub use pit::PointInTime;
pub use response::{EngineError, Error, Hit, SearchResponse, SearchTotal};
pub use transport::{Client, Engine, MultiSearchRequest};
