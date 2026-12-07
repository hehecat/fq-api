use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Json},
    routing::get,
    Router,
};
use fq_api::{services::clamp_search_size, state::AppState};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{net::SocketAddr, sync::Arc};
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[derive(Debug, Deserialize)]
struct SearchQuery {
    q: String,
    #[serde(default)]
    page: u32,
    #[serde(default = "default_10")]
    size: u32,
}

#[derive(Debug, Deserialize)]
struct CommentListQuery {
    #[serde(default = "default_20")]
    count: u32,
    #[serde(default)]
    cursor: String,
    #[serde(default = "default_1")]
    sort: i64,
    #[serde(default)]
    item_version: String,
}

#[derive(Debug, Deserialize)]
struct ReplyQuery {
    #[serde(default = "default_20")]
    count: u32,
    #[serde(default)]
    cursor: String,
}

fn default_10() -> u32 { 10 }
fn default_20() -> u32 { 20 }
fn default_1() -> i64 { 1 }

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::registry()
        .with(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,fq_api=debug".into()))
        .with(tracing_subscriber::fmt::layer())
        .init();

    let state = Arc::new(AppState::new()?);
    match state.crypto.load_key_from_disk() {
        Err(e) => tracing::warn!("load local aes key failed: {e:#}"),
        Ok(()) => tracing::info!("crypto keys ready: {:?}", state.crypto.any_key().map(|(v, _)| v)),
    }
    tracing::info!("font map dir: {} (set FQ_FONT_MAP_DIR to override)", state.fonts.map_dir().display());

    let app = Router::new()
        .route("/", get(health))
        .route("/health", get(health))
        .route("/api/search", get(search))
        .route("/api/book/{book_id}", get(book_detail))
        .route("/api/book/{book_id}/directory", get(directory))
        .route("/api/book/{book_id}/chapter/{item_id}", get(chapter))
        .route("/api/book/{book_id}/chapter/{item_id}/raw", get(chapter_raw))
        .route("/api/book/{book_id}/chapter/{item_id}/comments", get(chapter_comments))
        .route("/api/book/{book_id}/chapter/{item_id}/comments/{para_index}", get(chapter_comment_list))
        .route("/api/comment/{comment_id}/replies", get(comment_replies))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state);

    let port: u16 = std::env::var("PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(18080);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    tracing::info!("fq-api listening on http://{addr}");
    axum::serve(tokio::net::TcpListener::bind(addr).await?, app).await?;
    Ok(())
}

fn ok(data: impl serde::Serialize) -> Json<Value> {
    Json(json!({ "code": 0, "data": data }))
}

async fn health(State(s): State<Arc<AppState>>) -> impl IntoResponse {
    let key = s.crypto.any_key();
    Json(json!({
        "ok": true, "service": "fq-api",
        "features": ["search", "book", "directory", "chapter", "font_decode", "paragraph_comments"],
        "has_aes_key": key.is_some(), "key_version": key.map(|(v, _)| v),
        "font_map_dir": s.fonts.map_dir().display().to_string(),
    }))
}

async fn search(State(s): State<Arc<AppState>>, Query(q): Query<SearchQuery>) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.web.search_books(&q.q, q.page, clamp_search_size(q.size)).await?))
}

async fn book_detail(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.web.book_detail(&id).await?))
}

async fn directory(State(s): State<Arc<AppState>>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.web.directory(&id).await?))
}

async fn chapter(State(s): State<Arc<AppState>>, Path((b, i)): Path<(String, String)>) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.chapter.get_chapter(&b, &i, false).await?))
}

async fn chapter_raw(State(s): State<Arc<AppState>>, Path((b, i)): Path<(String, String)>) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.chapter.get_chapter(&b, &i, true).await?))
}

async fn chapter_comments(State(s): State<Arc<AppState>>, Path((b, i)): Path<(String, String)>) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.comments.stats(&b, &i).await?))
}

async fn chapter_comment_list(
    State(s): State<Arc<AppState>>,
    Path((b, i, p)): Path<(String, String, i64)>,
    Query(q): Query<CommentListQuery>,
) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.comments.list(&b, &i, p, q.count, &q.cursor, q.sort, &q.item_version).await?))
}

async fn comment_replies(
    State(s): State<Arc<AppState>>,
    Path(cid): Path<String>,
    Query(q): Query<ReplyQuery>,
) -> Result<Json<Value>, ApiError> {
    Ok(ok(s.comments.replies(&cid, q.count, &q.cursor).await?))
}

struct ApiError(anyhow::Error);

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self { Self(e) }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        (StatusCode::BAD_GATEWAY, Json(json!({ "code": 502, "message": format!("{:#}", self.0) }))).into_response()
    }
}
