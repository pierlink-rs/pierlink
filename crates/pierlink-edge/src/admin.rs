use crate::config::EdgeConfig;
use crate::registry::{ActiveSession, SessionRegistry};
use crate::store::EventStore;
use anyhow::Result;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use chrono::Utc;
use pierlink_proto::ReplayResponse;
use serde::Deserialize;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;
use tracing::info;

#[derive(Clone)]
pub struct AdminState {
    pub cfg: Arc<EdgeConfig>,
    pub store: EventStore,
    pub registry: SessionRegistry,
}

#[derive(Debug, Deserialize)]
struct EventsQuery {
    subdomain: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct ReplayPendingQuery {
    #[serde(default)]
    include_failed: bool,
}

const INSPECT_HTML: &str = include_str!("inspect.html");

pub async fn run_admin_server(
    cfg: Arc<EdgeConfig>,
    store: EventStore,
    registry: SessionRegistry,
) -> Result<()> {
    let state = AdminState {
        cfg: cfg.clone(),
        store,
        registry,
    };

    let app = Router::new()
        .route("/", get(inspect_ui))
        .route("/inspect", get(inspect_ui))
        .route("/healthz", get(healthz))
        .route("/api/sessions", get(list_sessions))
        .route("/api/events", get(list_events))
        .route("/api/events/{event_id}", get(get_event))
        .route("/api/events/{event_id}/replay", post(replay_event))
        .route(
            "/api/subdomains/{subdomain}/replay-pending",
            post(replay_pending),
        )
        .route("/api/cleanup", post(cleanup_expired))
        .with_state(state);

    let listener = TcpListener::bind(&cfg.admin_addr).await?;
    info!(addr = %cfg.admin_addr, "admin/inspect API listening");
    axum::serve(listener, app).await?;
    Ok(())
}

fn check_auth(cfg: &EdgeConfig, headers: &HeaderMap) -> Result<(), Response> {
    let Some(ref required) = cfg.admin_token else {
        return Ok(());
    };
    let provided = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));
    match provided {
        Some(tok) if tok.as_bytes().ct_eq(required.as_bytes()).unwrap_u8() == 1 => Ok(()),
        _ => Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response()),
    }
}

async fn inspect_ui() -> impl IntoResponse {
    Html(INSPECT_HTML)
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, Json(serde_json::json!({ "ok": true })))
}

async fn list_sessions(State(state): State<AdminState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth(&state.cfg, &headers) {
        return r;
    }
    let now = Utc::now().timestamp_millis();
    let sessions = state.registry.list(&state.store, now);
    (StatusCode::OK, Json(sessions)).into_response()
}

async fn list_events(
    State(state): State<AdminState>,
    headers: HeaderMap,
    Query(q): Query<EventsQuery>,
) -> Response {
    if let Err(r) = check_auth(&state.cfg, &headers) {
        return r;
    }
    let limit = q.limit.unwrap_or(50);
    match state
        .store
        .list_events(q.subdomain.as_deref(), q.status.as_deref(), limit)
    {
        Ok(events) => (StatusCode::OK, Json(events)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn get_event(
    State(state): State<AdminState>,
    headers: HeaderMap,
    Path(event_id): Path<String>,
) -> Response {
    if let Err(r) = check_auth(&state.cfg, &headers) {
        return r;
    }
    match state.store.get_event(&event_id) {
        Ok(Some(ev)) => (StatusCode::OK, Json(ev.to_detail())).into_response(),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "error": "event_not_found" })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn replay_event(
    State(state): State<AdminState>,
    headers: HeaderMap,
    Path(event_id): Path<String>,
) -> Response {
    if let Err(r) = check_auth(&state.cfg, &headers) {
        return r;
    }
    let ev = match state.store.reset_event_to_pending(&event_id) {
        Ok(Some(ev)) => ev,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({ "error": "event_not_found" })),
            )
                .into_response();
        }
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    if let Some(session) = state.registry.get(&ev.subdomain) {
        let attempt = state
            .store
            .mark_attempt(&ev.event_id, Utc::now().timestamp_millis())
            .unwrap_or(ev.attempts + 1);
        let frame = ActiveSession::to_frame_from_event(&ev, true, attempt);
        if session.tx.send(frame).await.is_ok() {
            return (
                StatusCode::OK,
                Json(ReplayResponse {
                    event_id: ev.event_id,
                    subdomain: ev.subdomain,
                    dispatched: true,
                    status: "dispatched".into(),
                }),
            )
                .into_response();
        }
    }

    (
        StatusCode::ACCEPTED,
        Json(ReplayResponse {
            event_id: ev.event_id,
            subdomain: ev.subdomain,
            dispatched: false,
            status: "queued_pending".into(),
        }),
    )
        .into_response()
}

async fn replay_pending(
    State(state): State<AdminState>,
    headers: HeaderMap,
    Path(subdomain): Path<String>,
    Query(q): Query<ReplayPendingQuery>,
) -> Response {
    if let Err(r) = check_auth(&state.cfg, &headers) {
        return r;
    }
    let now = Utc::now().timestamp_millis();
    let events = match state
        .store
        .list_pending_for_replay(&subdomain, now, q.include_failed, 500)
    {
        Ok(evs) => evs,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": e.to_string() })),
            )
                .into_response();
        }
    };

    let Some(session) = state.registry.get(&subdomain) else {
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({
                "subdomain": subdomain,
                "dispatched": 0,
                "pending": events.len(),
                "status": "client_offline"
            })),
        )
            .into_response();
    };

    let mut dispatched = 0usize;
    for ev in &events {
        if session.has_ack_waiter(&ev.event_id) {
            continue;
        }
        let attempt = state
            .store
            .mark_attempt(&ev.event_id, Utc::now().timestamp_millis())
            .unwrap_or(ev.attempts + 1);
        let frame = ActiveSession::to_frame_from_event(ev, true, attempt);
        if session.tx.send(frame).await.is_err() {
            break;
        }
        dispatched += 1;
    }

    (
        StatusCode::OK,
        Json(serde_json::json!({
            "subdomain": subdomain,
            "dispatched": dispatched,
            "status": "dispatched"
        })),
    )
        .into_response()
}

async fn cleanup_expired(State(state): State<AdminState>, headers: HeaderMap) -> Response {
    if let Err(r) = check_auth(&state.cfg, &headers) {
        return r;
    }
    let now = Utc::now().timestamp_millis();
    match state.store.purge_expired(now) {
        Ok(deleted) => (
            StatusCode::OK,
            Json(serde_json::json!({ "deleted": deleted })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}
