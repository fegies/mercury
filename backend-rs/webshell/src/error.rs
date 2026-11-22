use appcore::evaluators::InvariantViolation;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wellspring::EvalError;

/// The RFC 8459 problem-details shape the ASP.NET OpenAPI document carries on
/// every error response. It is part of the published client contract even
/// though this shell currently answers errors with a plain-text body; the
/// spec keeps the contract the C# backend advertises.
#[derive(Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProblemDetails {
    pub r#type: Option<String>,
    pub title: Option<String>,
    pub status: Option<i32>,
    pub detail: Option<String>,
    pub instance: Option<String>,
}

#[derive(Debug)]
pub enum WebshellError {
    BadRequest(Option<String>),
    NotFound(Option<String>),
    Forbid(Option<String>),
    TooManyRequests(Option<String>),
    // Server-side faults the shell cannot express as a client-facing status
    // (storage IO, malformed trusted IdP data); mirrors the C# unhandled
    // exception path, which surfaces as a 500.
    Internal(Option<String>),
}

impl From<InvariantViolation> for WebshellError {
    fn from(value: InvariantViolation) -> Self {
        Self::BadRequest(Some(value.0))
    }
}

impl From<EvalError> for WebshellError {
    fn from(value: EvalError) -> Self {
        let message = match value {
            EvalError::StoreError(error) => error.to_string(),
            other => format!("{other:?}"),
        };
        Self::Internal(Some(message))
    }
}

impl From<std::io::Error> for WebshellError {
    fn from(error: std::io::Error) -> Self {
        Self::Internal(Some(error.to_string()))
    }
}

impl From<reqwest::Error> for WebshellError {
    fn from(error: reqwest::Error) -> Self {
        Self::Internal(Some(error.to_string()))
    }
}

impl IntoResponse for WebshellError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Forbid(message) => (StatusCode::FORBIDDEN, message),
            Self::TooManyRequests(message) => (StatusCode::TOO_MANY_REQUESTS, message),
            Self::Internal(message) => (StatusCode::INTERNAL_SERVER_ERROR, message),
        };

        // Client-facing 500s stay empty (the C# unhandled-exception path
        // returns a bare status): internal messages can carry connection
        // strings and paths. They go to the log instead.
        let mut response = match (status, message) {
            (StatusCode::INTERNAL_SERVER_ERROR, message) => {
                if let Some(message) = &message {
                    tracing::error!("internal error: {message}");
                }
                Response::default()
            }
            (_, Some(message)) => (
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                message,
            )
                .into_response(),
            (_, None) => Response::default(),
        };
        *response.status_mut() = status;
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn body(response: Response) -> axum::body::Bytes {
        axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn invariant_violation_becomes_bad_request_with_message() {
        let response = WebshellError::from(InvariantViolation("Auction does not exist.".into()))
            .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/plain; charset=utf-8"
        );
        assert_eq!(body(response).await, "Auction does not exist.");
    }

    #[tokio::test]
    async fn message_is_sent_as_plain_text_body() {
        let response = WebshellError::TooManyRequests(Some("slow down".into())).into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "text/plain; charset=utf-8"
        );
        assert_eq!(body(response).await, "slow down");
    }

    #[tokio::test]
    async fn internal_error_maps_to_an_empty_500_body() {
        let response = WebshellError::Internal(Some("disk full".into())).into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(response.headers().get(header::CONTENT_TYPE).is_none());
        assert!(body(response).await.is_empty());
    }

    #[test]
    fn io_errors_become_internal_errors() {
        assert!(matches!(
            WebshellError::from(std::io::Error::other("boom")),
            WebshellError::Internal(_)
        ));
    }

    #[tokio::test]
    async fn eval_errors_become_internal_errors() {
        assert!(matches!(
            WebshellError::from(EvalError::ExpansionsExhausted),
            WebshellError::Internal(_)
        ));
        let response = WebshellError::from(EvalError::StoreError(Box::new(
            std::io::Error::other("db down"),
        )))
        .into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body(response).await.is_empty());
    }

    #[tokio::test]
    async fn absent_message_leaves_body_and_content_type_empty() {
        for (status, error) in [
            (StatusCode::BAD_REQUEST, WebshellError::BadRequest(None)),
            (StatusCode::NOT_FOUND, WebshellError::NotFound(None)),
            (StatusCode::FORBIDDEN, WebshellError::Forbid(None)),
            (
                StatusCode::TOO_MANY_REQUESTS,
                WebshellError::TooManyRequests(None),
            ),
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                WebshellError::Internal(None),
            ),
        ] {
            let response = error.into_response();
            assert_eq!(response.status(), status);
            assert!(response.headers().get(header::CONTENT_TYPE).is_none());
            assert!(body(response).await.is_empty());
        }
    }
}
