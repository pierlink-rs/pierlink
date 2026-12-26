use crate::config::EdgeConfig;
use crate::registry::{AckOutcome, ActiveSession, SessionRegistry};
use crate::store::EventStore;
use anyhow::Result;
use chrono::Utc;
use pierlink_proto::{read_frame, validate_subdomain, write_frame, ClientFrame, ServerFrame, PROTOCOL_VERSION};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio::time::{interval, timeout};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, info, warn};

pub async fn run_tunnel_server(
    cfg: Arc<EdgeConfig>,
    store: EventStore,
    registry: SessionRegistry,
    tls_acceptor: Option<TlsAcceptor>,
) -> Result<()> {
    let listener = TcpListener::bind(&cfg.tunnel_addr).await?;
    info!(
        addr = %cfg.tunnel_addr,
        tls = tls_acceptor.is_some(),
        "tunnel control plane listening"
    );

    loop {
        let (tcp_stream, peer_addr) = listener.accept().await?;
        let _ = tcp_stream.set_nodelay(true);
        let cfg = cfg.clone();
        let store = store.clone();
        let registry = registry.clone();
        let tls_acceptor = tls_acceptor.clone();

        tokio::spawn(async move {
            let res = match tls_acceptor {
                Some(acceptor) => match timeout(Duration::from_secs(10), acceptor.accept(tcp_stream)).await {
                    Ok(Ok(tls_stream)) => {
                        handle_connection(tls_stream, peer_addr, cfg, store, registry).await
                    }
                    Ok(Err(e)) => {
                        debug!(peer = %peer_addr, error = %e, "tunnel TLS handshake failed");
                        return;
                    }
                    Err(_) => {
                        debug!(peer = %peer_addr, "tunnel TLS handshake timed out");
                        return;
                    }
                },
                None => handle_connection(tcp_stream, peer_addr, cfg, store, registry).await,
            };
            if let Err(e) = res {
                warn!(peer = %peer_addr, error = %e, "tunnel connection ended with error");
            }
        });
    }
}

async fn handle_connection<S>(
    stream: S,
    peer_addr: SocketAddr,
    cfg: Arc<EdgeConfig>,
    store: EventStore,
    registry: SessionRegistry,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);

    // 1. Expect Hello within 5 seconds
    let hello: ClientFrame = match timeout(Duration::from_secs(5), read_frame(&mut reader)).await {
        Ok(Ok(f)) => f,
        Ok(Err(e)) => {
            debug!(peer = %peer_addr, error = %e, "failed reading Hello frame");
            return Ok(());
        }
        Err(_) => {
            debug!(peer = %peer_addr, "Hello frame timed out");
            return Ok(());
        }
    };

    let (protocol_version, raw_subdomain, token, client_version, resume_from_seq) = match hello {
        ClientFrame::Hello {
            protocol_version,
            subdomain,
            token,
            client_version,
            resume_from_seq,
        } => (protocol_version, subdomain, token, client_version, resume_from_seq),
        _ => {
            let _ = write_frame(
                &mut writer,
                &ServerFrame::Error {
                    code: "expected_hello".into(),
                    message: "first frame must be hello".into(),
                },
            )
            .await;
            return Ok(());
        }
    };

    if protocol_version != PROTOCOL_VERSION {
        let _ = write_frame(
            &mut writer,
            &ServerFrame::Error {
                code: "protocol_mismatch".into(),
                message: format!("unsupported protocol_version {protocol_version}, expected {PROTOCOL_VERSION}"),
            },
        )
        .await;
        return Ok(());
    }

    let subdomain = match validate_subdomain(&raw_subdomain) {
        Ok(s) => s,
        Err(msg) => {
            let _ = write_frame(
                &mut writer,
                &ServerFrame::Error {
                    code: "invalid_subdomain".into(),
                    message: msg,
                },
            )
            .await;
            return Ok(());
        }
    };

    if token.trim().is_empty() {
        let _ = write_frame(
            &mut writer,
            &ServerFrame::Error {
                code: "missing_token".into(),
                message: "auth token must not be empty".into(),
            },
        )
        .await;
        return Ok(());
    }

    if let Some(ref required) = cfg.required_token {
        let ok = required.as_bytes().ct_eq(token.as_bytes()).unwrap_u8() == 1;
        if !ok {
            let _ = write_frame(
                &mut writer,
                &ServerFrame::Error {
                    code: "unauthorized".into(),
                    message: "invalid shared token".into(),
                },
            )
            .await;
            return Ok(());
        }
    }

    let now_ms = Utc::now().timestamp_millis();
    let session_id = crate::new_uuid_v4();

    if let Err(e) = store.verify_or_register_subdomain(&subdomain, &token, &session_id, now_ms) {
        let _ = write_frame(
            &mut writer,
            &ServerFrame::Error {
                code: "unauthorized".into(),
                message: e.to_string(),
            },
        )
        .await;
        return Ok(());
    }

    let (tx, mut rx) = mpsc::channel::<ServerFrame>(1024);
    let (session, mut kick_rx) = ActiveSession::new(
        session_id.clone(),
        subdomain.clone(),
        client_version.clone(),
        peer_addr.to_string(),
        now_ms,
        tx.clone(),
    );

    // Snapshot pending events BEFORE registering the new session so incoming live webhooks
    // arriving right after registration are never double-dispatched by auto-replay.
    let initial_pending = store
        .list_pending_for_replay(&subdomain, now_ms, false, 1000)
        .unwrap_or_default();
    let pending_count = initial_pending.len() as u64;

    // Atomic registration + zombie session takeover
    let replaced = registry.register(session.clone());
    let replaced_session_id = replaced.map(|old| old.session_id.clone());
    let _ = store.record_session_open(
        &session_id,
        &subdomain,
        &client_version,
        &peer_addr.to_string(),
        now_ms,
    );

    let public_url = cfg.public_url_for(&subdomain);

    info!(
        session_id = %session_id,
        subdomain = %subdomain,
        public_url = %public_url,
        replaced = ?replaced_session_id,
        pending_count,
        resume_from_seq = ?resume_from_seq,
        "client session connected"
    );

    // Dedicated writer task with per-frame write timeout
    let (writer_dead_tx, mut writer_dead_rx) = tokio::sync::oneshot::channel::<()>();
    let writer_session_id = session_id.clone();
    let writer_task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            match timeout(Duration::from_secs(10), write_frame(&mut writer, &frame)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    debug!(session_id = %writer_session_id, error = %e, "writer loop ended");
                    let _ = writer_dead_tx.send(());
                    break;
                }
                Err(_) => {
                    warn!(session_id = %writer_session_id, "tunnel frame write timed out");
                    let _ = writer_dead_tx.send(());
                    break;
                }
            }
        }
    });

    // Send Welcome first
    let _ = tx
        .send(ServerFrame::Welcome {
            session_id: session_id.clone(),
            subdomain: subdomain.clone(),
            public_url,
            replaced_session_id,
            heartbeat_interval_secs: cfg.heartbeat_interval_secs,
            pending_count,
        })
        .await;

    // Auto-replay snapshotted pending events captured while offline
    if !initial_pending.is_empty() {
        let replay_store = store.clone();
        let replay_sub = subdomain.clone();
        let replay_tx = tx.clone();
        let replay_sid = session_id.clone();
        tokio::spawn(async move {
            info!(
                session_id = %replay_sid,
                subdomain = %replay_sub,
                count = initial_pending.len(),
                "starting automatic replay of buffered events"
            );
            for ev in initial_pending {
                let attempt = replay_store
                    .mark_attempt(&ev.event_id, Utc::now().timestamp_millis())
                    .unwrap_or(ev.attempts + 1);
                let frame = ActiveSession::to_frame_from_event(&ev, true, attempt);
                if replay_tx.send(frame).await.is_err() {
                    break;
                }
            }
        });
    }

    // Main reader loop with short heartbeat timeout & kick signal
    let timeout_ms = (cfg.heartbeat_timeout_secs as i64) * 1000;
    let mut watchdog = interval(Duration::from_secs(2));
    watchdog.tick().await;

    let disconnect_reason: String = loop {
        tokio::select! {
            _ = &mut writer_dead_rx => {
                break "writer_failed".into();
            }
            changed = kick_rx.changed() => {
                let reason = kick_rx.borrow().clone().unwrap_or_else(|| "kicked".into());
                if changed.is_ok() {
                    // Brief pause so Kicked frame flushes over TLS
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                break reason;
            }
            _ = watchdog.tick() => {
                let idle_ms = Utc::now().timestamp_millis() - session.last_seen();
                if idle_ms > timeout_ms {
                    info!(session_id = %session_id, subdomain = %subdomain, idle_ms, "evicting stale/zombie session");
                    break "heartbeat_timeout".into();
                }
            }
            frame_res = read_frame::<_, ClientFrame>(&mut reader) => {
                match frame_res {
                    Ok(ClientFrame::Ping { ts_ms }) => {
                        session.touch(Utc::now().timestamp_millis());
                        if tx.send(ServerFrame::Pong { ts_ms }).await.is_err() {
                            break "writer_closed".into();
                        }
                    }
                    Ok(ClientFrame::WebhookAck {
                        event_id,
                        status_code,
                        error,
                        latency_ms,
                        resp_headers,
                        resp_body_b64,
                    }) => {
                        let now = Utc::now().timestamp_millis();
                        session.touch(now);
                        match store.record_ack(&event_id, status_code, error.as_deref(), latency_ms, now) {
                            Ok(status) => {
                                info!(
                                    subdomain = %subdomain,
                                    event_id = %event_id,
                                    status = %status,
                                    status_code = ?status_code,
                                    latency_ms,
                                    "webhook ack received"
                                );
                                session.resolve_ack(
                                    &event_id,
                                    AckOutcome {
                                        status,
                                        status_code,
                                        error,
                                        latency_ms,
                                        resp_headers,
                                        resp_body_b64,
                                    },
                                );
                            }
                            Err(e) => warn!(event_id = %event_id, error = %e, "failed persisting webhook ack"),
                        }
                    }
                    Ok(ClientFrame::Hello { .. }) => {
                        warn!(session_id = %session_id, "unexpected duplicate Hello frame");
                        break "duplicate_hello".into();
                    }
                    Err(e) => {
                        debug!(session_id = %session_id, error = %e, "client disconnected");
                        break format!("read_ended:{e}");
                    }
                }
            }
        }
    };

    session.clear_ack_waiters();
    registry.unregister_if_same(&subdomain, &session_id);
    let _ = store.record_session_close(
        &session_id,
        &disconnect_reason,
        Utc::now().timestamp_millis(),
    );
    drop(tx);
    let _ = timeout(Duration::from_secs(2), writer_task).await;

    info!(
        session_id = %session_id,
        subdomain = %subdomain,
        reason = %disconnect_reason,
        "client session closed"
    );
    Ok(())
}
