use std::{error, fmt};

use super::SearchDiagnostic;

/// A failure while building a search request or formatting its response.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SearchError {
    /// A filter expression could not be parsed.
    Filter(String),
    /// Facet configuration could not be compiled.
    Facet(String),
    /// Keyword query or scoring configuration was invalid.
    Query(String),
    /// A diagnostic rejected by strict request construction.
    Diagnostic(SearchDiagnostic),
    /// The hit response was incomplete or contained an engine error.
    Response(String),
    /// The facet response was incomplete or could not be formatted.
    FacetResponse(String),
}

impl fmt::Display for SearchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Filter(message)
            | Self::Facet(message)
            | Self::Query(message)
            | Self::Response(message)
            | Self::FacetResponse(message) => message,
            Self::Diagnostic(diagnostic) => &diagnostic.message,
        };
        formatter.write_str(message)
    }
}

impl error::Error for SearchError {}

/// A page number was zero or its offset exceeded `usize::MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaginationError {
    /// The requested one-based page number.
    pub page: usize,
    /// The requested number of hits per page.
    pub per_page: usize,
}

impl fmt::Display for PaginationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Page {} of {} results is out of range.",
            self.page, self.per_page
        )
    }
}

impl error::Error for PaginationError {}
