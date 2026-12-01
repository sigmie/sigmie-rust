//! Async execution of Elasticsearch and OpenSearch requests.

mod collection;
mod definition;
mod document;
mod generation;
pub(crate) use generation::literal_name;
mod index;
mod lifecycle;
mod pit;
mod rebuild;
mod resources;
mod response;
mod transport;
mod update;

pub use collection::{Collection, CollectionHook, HookContext, Refresh};
pub use definition::IndexDefinition;
pub use document::{BulkItem, BulkOperation, BulkResponse, Document, Revision, SourceFilter};
pub use index::AliasAction;
pub use lifecycle::{IndexMetadata, ManagedIndex};
pub use pit::PointInTime;
pub(crate) use pit::Scan;
pub use rebuild::IndexRebuild;
pub use response::{EngineError, Error, Hit, SearchResponse, SearchTotal};
pub use transport::{Client, Engine, MultiSearchRequest};
pub use update::IndexUpdateTask;
