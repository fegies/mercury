use appcore::evaluators::InvariantViolation;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

#[derive(Debug)]
pub enum WebshellError {
    BadRequest(Option<String>),
    NotFound(Option<String>),
    Forbid(Option<String>),
    TooManyRequests(Option<String>),
}

impl From<InvariantViolation> for WebshellError {
    fn from(value: InvariantViolation) -> Self {
        Self::BadRequest(Some(value.0))
    }
}

impl IntoResponse for WebshellError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            Self::BadRequest(message) => (StatusCode::BAD_REQUEST, message),
            Self::NotFound(message) => (StatusCode::NOT_FOUND, message),
            Self::Forbid(message) => (StatusCode::FORBIDDEN, message),
            Self::TooManyRequests(message) => (StatusCode::TOO_MANY_REQUESTS, message),
        };
        let mut response = match message {
            Some(message) => (
                [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
                message,
            )
                .into_response(),
            None => Response::default(),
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
    async fn absent_message_leaves_body_and_content_type_empty() {
        for (status, error) in [
            (StatusCode::BAD_REQUEST, WebshellError::BadRequest(None)),
            (StatusCode::NOT_FOUND, WebshellError::NotFound(None)),
            (StatusCode::FORBIDDEN, WebshellError::Forbid(None)),
            (
                StatusCode::TOO_MANY_REQUESTS,
                WebshellError::TooManyRequests(None),
            ),
        ] {
            let response = error.into_response();
            assert_eq!(response.status(), status);
            assert!(response.headers().get(header::CONTENT_TYPE).is_none());
            assert!(body(response).await.is_empty());
        }
    }
}
