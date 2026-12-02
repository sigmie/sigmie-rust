//! Schema-aware, offline Elasticsearch and OpenSearch request construction.
pub mod aggregation;
pub mod analysis;
mod builder;
mod date;
mod facet;
mod filter;
mod inner_hits;
mod input;
pub use input::{FormatterParameters, SearchInput};
mod mapping;
pub mod query;
mod response;
pub(crate) use response::check as check_response;
mod sort;
mod validation;
pub use builder::{Search, SearchHits};
pub use crate::index::IndexSearch;
pub use facet::{Facets, parse_facets, parse_facets_with_filter};
pub use filter::{Parsed, parse_filter, parse_filter_clause, parse_inclusive_range, parse_filter_for_facet};
pub use inner_hits::InnerHits;
pub use mapping::{Field, Mappings, Properties};
pub use sort::{parse_sort,parse_sort_bytes};

mod template;
pub use template::{SearchTemplate, StoredTemplate};

mod multi;
mod semantic;
pub use semantic::PreparedSemanticSearch;
pub use multi::{MultiSearch, MultiSearchHits, MultiSearchResult, MultiSearchResults};
pub use response::{SearchDiagnostic, SearchPagination, SearchResult};
