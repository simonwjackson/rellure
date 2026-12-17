use super::contract::{NodeJoinOutcome, RpcNodeIdentity, RpcRequest, RpcResponse};
use super::dispatch;
use crate::api::AppState;
use axum::extract::{rejection::JsonRejection, State};
use axum::http::{header, HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use reader_node::{Member, Node};
use std::sync::Arc;

pub async fn rpc(
    State(state): State<Arc<AppState>>,
    node: Option<axum::Extension<Arc<Node>>>,
    headers: HeaderMap,
    body: Result<Json<RpcRequest>, JsonRejection>,
) -> Response {
    if !same_origin_request(&headers) {
        return (StatusCode::FORBIDDEN, "cross-origin RPC is not allowed").into_response();
    }
    let Json(request) = match body {
        Ok(request) => request,
        Err(error) => return (StatusCode::BAD_REQUEST, error.body_text()).into_response(),
    };
    if let RpcRequest::NodeJoin(request) = request {
        let mut outcome = NodeJoinOutcome::Unavailable;
        if let (Some(axum::Extension(node)), Ok(id)) = (node, request.id.parse()) {
            if node
                .introduce(Member {
                    id,
                    name: request.name,
                })
                .await
                .is_ok()
            {
                outcome = NodeJoinOutcome::Pending(RpcNodeIdentity {
                    id: node.id().to_string(),
                });
            }
        }
        return Json(RpcResponse::NodeJoin(outcome)).into_response();
    }
    match tokio::task::spawn_blocking(move || dispatch::dispatch(&state, request)).await {
        Ok(response) => Json(response).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, "RPC worker failed").into_response(),
    }
}

fn same_origin_request(headers: &HeaderMap) -> bool {
    if headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| !matches!(value, "same-origin" | "none"))
    {
        return false;
    }
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };
    let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    origin
        .parse::<Uri>()
        .ok()
        .and_then(|uri| uri.authority().map(|authority| authority.as_str() == host))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn rejects_cross_site_fetches_and_mismatched_origins() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("reader.example"));
        headers.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(!same_origin_request(&headers));

        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://malicious.example"),
        );
        assert!(!same_origin_request(&headers));

        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://reader.example"),
        );
        assert!(same_origin_request(&headers));
    }
}
