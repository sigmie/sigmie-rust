//! Schema-aware, offline Elasticsearch and OpenSearch request construction.
pub mod aggregation;
pub mod analysis;
mod builder;
mod date;
mod facet;
mod filter;
mod inner_hits;
mod mapping;
pub mod query;
mod response;
pub(crate) use response::check as check_response;
mod sort;
mod validation;
pub use builder::Search;
pub use facet::{Facets, parse_facets};
pub use filter::{Parsed, parse_filter};
pub use inner_hits::InnerHits;
pub use mapping::{Field, Properties};
pub use sort::parse_sort;

mod template;
pub use template::{SearchTemplate, StoredTemplate};

mod multi;
pub use multi::{MultiSearch, MultiSearchHits, MultiSearchResults};
