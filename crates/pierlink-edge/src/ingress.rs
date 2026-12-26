use crate::config::EdgeConfig;
use crate::registry::{ActiveSession, SessionRegistry};
use crate::store::{EventStore, NewEvent};
use anyhow::Result;
use axum::{
    body::Body,
    extract::{Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chrono::Utc;
use http_body_util_compat::collect_body_limited;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use pierlink_proto::{
    extract_subdomain_from_host, is_hop_by_hop_header, validate_subdomain, HeaderPair,
    IngressResponse,
};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::time::timeout;
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

#[derive(Clone)]
pub struct IngressState {
    pub cfg: Arc<EdgeConfig>,
    pub store: EventStore,
    pub registry: SessionRegistry,
}

pub async fn run_ingress_server(
    cfg: Arc<EdgeConfig>,
    store: EventStore,
    registry: SessionRegistry,
    tls_acceptor: Option<TlsAcceptor>,
) -> Result<()> {
    let state = IngressState {
        cfg: cfg.clone(),
        store,
        registry,
    };
    let app = Router::new()
        .fallback(handle_ingress)
        .with_state(state);

    let listener = TcpListener::bind(&cfg.ingress_addr).await?;
    info!(
        addr = %cfg.ingress_addr,
        base_domain = %cfg.base_domain,
        tls = tls_acceptor.is_some(),
        "webhook ingress server listening"
    );

    match tls_acceptor {
        Some(acceptor) => {
            loop {
                let (tcp_stream, peer_addr) = listener.accept().await?;
                let _ = tcp_stream.set_nodelay(true);
                let acceptor = acceptor.clone();
                let app = app.clone();
                tokio::spawn(async move {
                    let tls_stream = match timeout(Duration::from_secs(10), acceptor.accept(tcp_stream)).await {
                        Ok(Ok(s)) => s,
                        Ok(Err(e)) => {
                            debug!(peer = %peer_addr, error = %e, "ingress TLS handshake failed");
                            return;
                        }
                        Err(_) => {
                            debug!(peer = %peer_addr, "ingress TLS handshake timed out");
                            return;
                        }
                    };
                    let io = TokioIo::new(tls_stream);
                    let service = TowerToHyperService::new(app);
                    if let Err(e) = http1::Builder::new().serve_connection(io, service).await {
                        debug!(peer = %peer_addr, error = %e, "ingress HTTP connection ended");
                    }
                });
            }
        }
        None => {
            axum::serve(listener, app).await?;
            Ok(())
        }
    }
}

async fn handle_ingress(State(state): State<IngressState>, req: Request<Body>) -> Response {
    let path = req.uri().path().to_string();
    if path == "/_health" {
        return (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response();
    }

    let method = req.method().as_str().to_string();
    let query = req.uri().query().map(ToOwned::to_owned);
    let headers = req.headers().clone();

    let raw_subdomain = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .and_then(|host| extract_subdomain_from_host(host, &state.cfg.base_domain))
        .or_else(|| {
            headers
                .get("x-pierlink-subdomain")
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned)
        });

    let subdomain = match raw_subdomain {
        Some(raw) => match validate_subdomain(&raw) {
            Ok(s) => s,
            Err(msg) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": "invalid_subdomain", "message": msg })),
                )
                    .into_response();
            }
        },
        None => {
            return (
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({
                    "error": "unknown_host",
                    "message": format!("expected <subdomain>.{} or X-Pierlink-Subdomain header", state.cfg.base_domain)
                })),
            )
                .into_response();
        }
    };

    let body_bytes = match collect_body_limited(req.into_body(), state.cfg.max_body_bytes).await {
        Ok(b) => b,
        Err(BodyReadError::TooLarge) => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({
                    "error": "payload_too_large",
                    "max_body_bytes": state.cfg.max_body_bytes
                })),
            )
                .into_response();
        }
        Err(BodyReadError::Read(e)) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "body_read_error", "message": e })),
            )
                .into_response();
        }
    };

    let header_pairs = collect_headers(&headers);
    let now_ms = Utc::now().timestamp_millis();
    let expires_at_ms = now_ms + state.cfg.retention_secs * 1000;
    let event_id = crate::new_uuid_v4();

    // Persist FIRST in SQLite for at-least-once durability
    let stored = match state.store.insert_event(NewEvent {
        event_id: &event_id,
        subdomain: &subdomain,
        method: &method,
        path: &path,
        query: query.as_deref(),
        headers: &header_pairs,
        body: &body_bytes,
        received_at_ms: now_ms,
        expires_at_ms,
    }) {
        Ok(ev) => ev,
        Err(e) => {
            warn!(subdomain = %subdomain, error = %e, "failed persisting incoming webhook");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": "storage_error", "message": e.to_string() })),
            )
                .into_response();
        }
    };

    // If a client is connected, attempt immediate live delivery
    if let Some(session) = state.registry.get(&subdomain) {
        let ack_rx = session.register_ack_waiter(stored.event_id.clone());
        let attempt = state
            .store
            .mark_attempt(&stored.event_id, Utc::now().timestamp_millis())
            .unwrap_or(1);
        let frame = ActiveSession::to_frame_from_event(&stored, false, attempt);

        if session.tx.send(frame).await.is_ok() {
            let wait = Duration::from_millis(state.cfg.live_ack_timeout_ms);
            match timeout(wait, ack_rx).await {
                Ok(Ok(outcome)) => {
                    return build_live_response(
                        &method,
                        &stored.event_id,
                        stored.seq,
                        &subdomain,
                        outcome,
                    );
                }
                Ok(Err(_)) | Err(_) => {
                    session.remove_ack_waiter(&stored.event_id);
                    // Wait timed out or session dropped; un-acked events are already 'pending' in
                    // SQLite, so do not overwrite in case an ACK landed right at the deadline.
                }
            }
        } else {
            session.remove_ack_waiter(&stored.event_id);
        }
    }

    info!(
        subdomain = %subdomain,
        event_id = %stored.event_id,
        seq = stored.seq,
        bytes = stored.body.len(),
        "webhook buffered on edge (client offline or ack timeout)"
    );

    let body = IngressResponse {
        event_id: stored.event_id.clone(),
        subdomain: stored.subdomain.clone(),
        seq: stored.seq,
        status: "buffered".into(),
        upstream_status: None,
        latency_ms: None,
        error: None,
    };
    with_event_headers(
        (StatusCode::ACCEPTED, Json(body)).into_response(),
        &stored.event_id,
        stored.seq,
        "buffered",
    )
}

fn build_live_response(
    method: &str,
    event_id: &str,
    seq: u64,
    subdomain: &str,
    outcome: crate::registry::AckOutcome,
) -> Response {
    if let (Some(code), None) = (outcome.status_code, outcome.error.as_deref()) {
        let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY);
        let body_bytes = if matches!(status, StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED)
            || method.eq_ignore_ascii_case("HEAD")
        {
            Vec::new()
        } else {
            outcome
                .resp_body_b64
                .as_deref()
                .and_then(|b64| BASE64.decode(b64).ok())
                .unwrap_or_default()
        };

        let mut resp = Response::new(Body::from(body_bytes));
        *resp.status_mut() = status;

        if let Some(headers) = outcome.resp_headers {
            let resp_headers = resp.headers_mut();
            for (k, v) in headers {
                if is_hop_by_hop_header(&k) || k.to_ascii_lowercase().starts_with("x-pierlink-") {
                    continue;
                }
                if let (Ok(name), Ok(val)) = (
                    HeaderName::from_bytes(k.as_bytes()),
                    HeaderValue::from_str(&v),
                ) {
                    resp_headers.append(name, val);
                }
            }
        }

        if let Ok(v) = HeaderValue::from_str(&outcome.latency_ms.to_string()) {
            resp.headers_mut().insert("x-pierlink-latency-ms", v);
        }
        return with_event_headers(resp, event_id, seq, outcome.status.as_str());
    }

    let body = IngressResponse {
        event_id: event_id.to_string(),
        subdomain: subdomain.to_string(),
        seq,
        status: outcome.status.as_str().to_string(),
        upstream_status: outcome.status_code,
        latency_ms: Some(outcome.latency_ms),
        error: outcome.error,
    };
    with_event_headers(
        (StatusCode::BAD_GATEWAY, Json(body)).into_response(),
        event_id,
        seq,
        outcome.status.as_str(),
    )
}

fn with_event_headers(mut resp: Response, event_id: &str, seq: u64, status: &str) -> Response {
    let h = resp.headers_mut();
    if let Ok(v) = HeaderValue::from_str(event_id) {
        h.insert("x-pierlink-event-id", v);
    }
    if let Ok(v) = HeaderValue::from_str(&seq.to_string()) {
        h.insert("x-pierlink-seq", v);
    }
    if let Ok(v) = HeaderValue::from_str(status) {
        h.insert("x-pierlink-status", v);
    }
    resp
}

fn collect_headers(headers: &HeaderMap) -> Vec<HeaderPair> {
    headers
        .iter()
        .filter_map(|(k, v)| {
            let val = v.to_str().ok()?;
            Some((k.as_str().to_string(), val.to_string()))
        })
        .collect()
}

enum BodyReadError {
    TooLarge,
    Read(String),
}

mod http_body_util_compat {
    use super::BodyReadError;
    use axum::body::{to_bytes, Body};

    pub async fn collect_body_limited(body: Body, limit: usize) -> Result<Vec<u8>, BodyReadError> {
        let bytes = to_bytes(body, limit).await.map_err(|e| {
            let msg = e.to_string();
            if msg.contains("length limit exceeded") {
                BodyReadError::TooLarge
            } else {
                BodyReadError::Read(msg)
            }
        })?;
        Ok(bytes.to_vec())
    }
}
