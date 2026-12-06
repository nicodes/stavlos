use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, Method, header},
    middleware::Next,
    response::Response,
};
use serde_json::json;
use tokio::sync::OwnedSemaphorePermit;

struct HeldBody<T> {
    body: Body,
    _retained: T,
}
impl<T: Unpin> http_body::Body for HeldBody<T> {
    type Data = bytes::Bytes;
    type Error = axum::Error;
    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        std::pin::Pin::new(&mut self.get_mut().body).poll_frame(cx)
    }
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> http_body::SizeHint {
        self.body.size_hint()
    }
}
pub fn hold(response: Response, permit: OwnedSemaphorePermit) -> Response {
    response.map(|body| {
        Body::new(HeldBody {
            body,
            _retained: permit,
        })
    })
}

#[derive(Clone, Copy)]
pub(crate) struct UnreadyRevision(pub &'static str);

pub(crate) async fn web_errors(request: Request, next: Next) -> Response {
    let head = request.method() == Method::HEAD;
    let id = request.headers()["x-request-id"].clone();
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("x-request-id"),
    );
    let status = response.status();
    if !status.is_client_error() && !status.is_server_error() {
        return response;
    }

    let code = match status.as_u16() {
        400 | 422 => "invalid_input",
        401 => "unauthenticated",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "payload_too_large",
        415 => "unsupported_media_type",
        429 => "rate_limited",
        500 => "internal_error",
        502 => "bad_gateway",
        503 => "service_unavailable",
        504 => "deadline_exceeded",
        _ => "http_error",
    };
    let mut payload = json!({"error": {
        "code": code,
        "message": status.canonical_reason().unwrap_or("Request failed"),
        "request_id": id.to_str().expect("generated request ID is ASCII"),
    }});
    if let Some(UnreadyRevision(revision)) = response.extensions_mut().remove() {
        payload["status"] = json!("unready");
        payload["revision"] = json!(revision);
    }
    let headers = response.headers_mut();
    headers.remove(header::CONTENT_LENGTH);
    headers.remove(header::CONTENT_ENCODING);
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    let body = if head {
        Body::empty()
    } else {
        Body::from(payload.to_string())
    };
    response.map(|source| {
        Body::new(HeldBody {
            body,
            _retained: source,
        })
    })
}
