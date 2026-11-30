//! `GET /events` (SSE) for completion notices (R2).

use crate::app::App;
use axum::Router;
use std::sync::Arc;

pub fn routes(_app: Arc<App>) -> Router {
    Router::new()
}
