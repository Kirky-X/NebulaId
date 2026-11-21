// Copyright (c) 2025-2026 Kirky.X🌠
// SPDX-License-Identifier: Apache-2.0

//! Auth test helpers shared by crate-internal test modules.
//!
//! Single source for the auth e2e router and request/header builders. Only
//! compiled for tests that enable the `server` feature, because the helpers
//! depend on the server middleware layer.

use std::sync::Arc;

use axum::{body::Body, http::Request, middleware::from_fn_with_state, routing::get, Router};
use base64::Engine;

use crate::server::middleware::api_key_auth::{auth_middleware_fn, ApiKeyAuth};

/// Build a test router with the auth middleware mounted; the handler returns 200 OK.
pub(crate) fn build_test_router(auth: Arc<ApiKeyAuth>) -> Router {
    Router::new()
        .route("/test", get(|| async { "ok" }))
        .layer(from_fn_with_state(auth, auth_middleware_fn))
}

/// Build a Basic auth header: `Basic base64(key_id:key_secret)`.
pub(crate) fn basic_auth_header(key_id: &str, key_secret: &str) -> String {
    let credentials = format!("{}:{}", key_id, key_secret);
    let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
    format!("Basic {}", encoded)
}

/// Build an ApiKey auth header: `ApiKey key_id:key_secret`.
pub(crate) fn api_key_header(key_id: &str, key_secret: &str) -> String {
    format!("ApiKey {}:{}", key_id, key_secret)
}

/// Build a GET /test request, optionally carrying an Authorization header.
pub(crate) fn make_request(auth_header: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().uri("/test").method("GET");
    if let Some(value) = auth_header {
        builder = builder.header("authorization", value);
    }
    builder.body(Body::empty()).unwrap()
}
