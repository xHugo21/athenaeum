use std::sync::Arc;

use axum::extract::Request;
use axum::http::header::{HeaderValue, CACHE_CONTROL, CONTENT_TYPE};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use minijinja::Environment;
use tower_http::compression::CompressionLayer;
use tower_http::services::ServeDir;

use crate::config;
use crate::templates;

#[derive(Clone)]
pub struct AppState {
    pub env: Arc<Environment<'static>>,
}

pub fn router() -> Router {
    let state = AppState {
        env: Arc::new(templates::environment()),
    };
    Router::new()
        .route("/", get(crate::books::index))
        .route("/stats", get(crate::stats::stats))
        .route("/calendar", get(crate::stats::calendar))
        .route("/api/books.json", get(crate::api::books_json))
        .route("/api/search", get(crate::api::search))
        .route("/db/download", get(crate::api::download_db))
        .route("/api/plugin/import", post(crate::import::plugin))
        .route("/import", post(crate::import::upload))
        .route("/vocabulary", get(crate::vocabulary::list))
        .route("/vocabulary/study", get(crate::vocabulary::study))
        .route("/vocabulary/learn", post(crate::vocabulary::learn))
        .route("/vocabulary/define", post(crate::vocabulary::define))
        .route("/chat", get(crate::chat::page).post(crate::chat::ask))
        .route("/tbr", get(crate::tbr::list).post(crate::tbr::add))
        .route("/tbr/{book_id}/delete", post(crate::tbr::delete))
        .route("/covers/{file}", get(crate::covers::serve))
        .route("/books", post(crate::books::add))
        .route("/books/bulk", post(crate::books::bulk))
        .route("/books/{book_id}", get(crate::books::detail))
        .route(
            "/books/{book_id}/edit",
            get(crate::books::edit_form).post(crate::books::edit),
        )
        .route("/books/{book_id}/rate", post(crate::books::rate))
        .route("/books/{book_id}/status", post(crate::books::set_status))
        .route("/books/{book_id}/clear-stats", post(crate::books::clear_stats))
        .route("/books/{book_id}/count-koreader", post(crate::books::count_koreader))
        .route("/books/{book_id}/delete", post(crate::books::delete_book))
        .route("/books/{book_id}/labels", post(crate::books::set_labels))
        .route("/labels/{label_id}/rename", post(crate::books::rename_label))
        .route("/labels/{label_id}/delete", post(crate::books::delete_label))
        .route("/books/{book_id}/annotations.md", get(crate::annotations::markdown))
        .route(
            "/books/{book_id}/annotations/edit",
            get(crate::annotations::edit_form).post(crate::annotations::save),
        )
        .route("/books/{book_id}/annotations/delete", post(crate::annotations::delete))
        .route("/books/{book_id}/cover", post(crate::covers::upload))
        .route("/books/{book_id}/cover/remove", post(crate::covers::remove))
        .route("/login", get(crate::auth::login_form).post(crate::auth::login))
        .route("/logout", post(crate::auth::logout))
        .nest_service("/static", ServeDir::new(config::static_dir()))
        .layer(middleware::from_fn(static_headers))
        .layer(middleware::from_fn(crate::auth::gate))
        .with_state(state)
        .layer(CompressionLayer::new())
}

async fn static_headers(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let mut response = next.run(request).await;
    if !path.starts_with("/static/") {
        return response;
    }
    let headers = response.headers_mut();
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_string();
    let replaced = if path.ends_with(".webmanifest") {
        Some("application/manifest+json".to_string())
    } else if content_type.starts_with("text/") && !content_type.contains("charset") {
        Some(format!("{content_type}; charset=utf-8"))
    } else {
        None
    };
    if let Some(value) = replaced.and_then(|v| HeaderValue::from_str(&v).ok()) {
        headers.insert(CONTENT_TYPE, value);
    }
    response
}
