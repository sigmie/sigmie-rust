use std::{error, fmt};

use laravel::http::StatusCode;
use sigmie::engine::Error as EngineError;

/// Driver errors that an application can inspect with `laravel::Error::downcast_ref`.
#[derive(Debug)]
pub enum SearchError {
    /// An unsupported search option, ranking, or model value.
    InvalidInput(String),
    /// The backend rejected the request. Its diagnostics are available through the error source.
    Rejected(EngineError),
    /// The backend could not serve the request.
    Unavailable(EngineError),
    /// An unexpected backend response or a failed operation.
    Backend(EngineError),
}

impl fmt::Display for SearchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => formatter.write_str(message),
            Self::Rejected(_) => formatter.write_str("The search backend rejected the request."),
            Self::Unavailable(_) => formatter.write_str("The search backend is unavailable."),
            Self::Backend(_) => formatter.write_str("The search backend could not complete the operation."),
        }
    }
}

impl error::Error for SearchError {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Self::InvalidInput(_) => None,
            Self::Rejected(error) | Self::Unavailable(error) | Self::Backend(error) => Some(error),
        }
    }
}

pub(crate) fn invalid(message: impl Into<String>) -> laravel::Error {
    laravel::Error::new(
        StatusCode::UNPROCESSABLE_ENTITY,
        SearchError::InvalidInput(message.into()),
    )
}

pub(crate) fn backend(error: EngineError) -> laravel::Error {
    let (status, error) = match error.status() {
        Some(400 | 413 | 422) => (StatusCode::UNPROCESSABLE_ENTITY, SearchError::Rejected(error)),
        Some(408 | 429 | 502..=504) => (StatusCode::SERVICE_UNAVAILABLE, SearchError::Unavailable(error)),
        None if matches!(error, EngineError::Transport(_) | EngineError::NoLiveNodes) => {
            (StatusCode::SERVICE_UNAVAILABLE, SearchError::Unavailable(error))
        }
        _ => (StatusCode::BAD_GATEWAY, SearchError::Backend(error)),
    };
    laravel::Error::new(status, error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use sigmie::engine::SearchResponse;

    #[test]
    fn laravel_status_and_public_message_preserve_the_backend_error_for_diagnostics() {
        let rejected = SearchResponse::decode(
            400,
            json!({"error": {
                "type": "illegal_argument_exception", "reason": "internal index details"
            }}),
        )
        .unwrap_err();
        let error = backend(rejected);
        assert_eq!(error.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(error.to_string(), "The search backend rejected the request.");
        let Some(SearchError::Rejected(source)) = error.downcast_ref::<SearchError>() else {
            panic!("expected the backend rejection to remain inspectable");
        };
        assert_eq!(source.reason(), Some("internal index details"));

        let unavailable = backend(EngineError::NoLiveNodes);
        assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(matches!(
            unavailable.downcast_ref::<SearchError>(),
            Some(SearchError::Unavailable(_))
        ));
        assert_eq!(invalid("Unsupported option").status(), StatusCode::UNPROCESSABLE_ENTITY);
    }
}
