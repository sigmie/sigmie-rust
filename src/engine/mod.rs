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

pub use collection::{Collection, CollectionHook, HookContext, HookFuture, Refresh};
pub use definition::IndexDefinition;
pub(crate) use definition::{normalized_settings, same_setting};
pub use document::{BulkItem, BulkOperation, BulkResponse, Document, Revision, SourceFilter};
pub use index::{AliasAction, ListedIndex};
pub use lifecycle::{IndexMetadata, ManagedIndex};
pub use pit::{PointInTime, Scan};
pub use rebuild::IndexRebuild;
pub use resources::LegacyIndexTemplate;
pub use response::{
    EngineError, Error, Hit, RequestDetails, SearchResponse, SearchTotal, TransportError, response_value,
};
pub use transport::{Client, Engine, MultiSearchRequest};
pub use update::IndexUpdateTask;
