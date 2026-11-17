//! HTTP/JSON API (ARCHITECTURE §8).

use crate::error::ApiError;
use crate::state::Orch;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

type Api = Result<Json<Value>, ApiError>;

#[derive(Deserialize)]
struct CreateEnv {
    image: String,
}

#[derive(Deserialize)]
struct ExecBody {
    argv: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    timeout_ms: Option<u64>,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct ForkBody {
    n: usize,
    #[serde(default = "default_true")]
    keep_parent: bool,
}

#[derive(Deserialize)]
struct SpawnBody {
    n: usize,
}

async fn create_env(State(o): State<Arc<Orch>>, Json(b): Json<CreateEnv>) -> Api {
    Ok(Json(json!({"env": o.create_env(&b.image).await?})))
}

async fn exec(State(o): State<Arc<Orch>>, Path(id): Path<String>, Json(b): Json<ExecBody>) -> Api {
    let r = o.exec(&id, b.argv, b.cwd, b.env, b.timeout_ms).await?;
    Ok(Json(json!({
        "code": r.code,
        "signal": r.signal,
        "stdout": String::from_utf8_lossy(&r.stdout),
        "stderr": String::from_utf8_lossy(&r.stderr),
        "timed_out": r.timed_out,
        "duration_ms": r.duration_ms,
    })))
}

async fn fork(State(o): State<Arc<Orch>>, Path(id): Path<String>, Json(b): Json<ForkBody>) -> Api {
    let (node, envs) = o.fork(&id, b.n, b.keep_parent).await?;
    Ok(Json(json!({"node": node, "envs": envs})))
}

async fn checkpoint(State(o): State<Arc<Orch>>, Path(id): Path<String>) -> Api {
    Ok(Json(json!({"node": o.checkpoint(&id).await?})))
}

async fn spawn(State(o): State<Arc<Orch>>, Path(id): Path<String>, Json(b): Json<SpawnBody>) -> Api {
    Ok(Json(json!({"envs": o.spawn(&id, b.n).await?})))
}

async fn delete_env(State(o): State<Arc<Orch>>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    o.delete_env(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_node(State(o): State<Arc<Orch>>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    o.delete_node(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn tree(State(o): State<Arc<Orch>>) -> Json<Value> {
    Json(o.tree())
}

async fn stats(State(o): State<Arc<Orch>>) -> Json<Value> {
    Json(o.stats())
}

pub fn router(orch: Arc<Orch>) -> Router {
    Router::new()
        .route("/envs", post(create_env))
        .route("/envs/{id}/exec", post(exec))
        .route("/envs/{id}/fork", post(fork))
        .route("/envs/{id}/checkpoint", post(checkpoint))
        .route("/envs/{id}", delete(delete_env))
        .route("/nodes/{id}/spawn", post(spawn))
        .route("/nodes/{id}", delete(delete_node))
        .route("/tree", get(tree))
        .route("/stats", get(stats))
        .with_state(orch)
}
