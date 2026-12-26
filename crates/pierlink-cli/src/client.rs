use crate::config::ConnectConfig;
use crate::forward::{forward_webhook, new_http_client, HttpClient};
use crate::tls::{build_tls_connector, parse_server_name};
use anyhow::{bail, Context, Result};
use pierlink_proto::{read_frame, write_frame, ClientFrame, ServerFrame, PROTOCOL_VERSION};
use rand::Rng;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{interval, sleep, timeout};
use tracing::{error, info, warn};

enum SessionExit {
    Reconnect,
    Fatal(String),
    Kicked(String),
}

pub async fn run_connect_loop(cfg: ConnectConfig) -> Result<()> {
    let http_client = new_http_client();
    let tls_connector = if cfg.no_tls {
        warn!("connecting with --no-tls (local debug mode only)");
        None
    } else {
        Some(build_tls_connector(
            cfg.ca_cert.as_deref(),
            cfg.insecure_skip_verify,
        )?)
    };

    let last_acked_seq = Arc::new(AtomicU64::new(0));
    let mut backoff_ms = cfg.reconnect_min_ms;

    loop {
        let resume_seq = {
            let v = last_acked_seq.load(Ordering::Relaxed);
            if v > 0 { Some(v) } else { None }
        };

        let result = run_single_session(
            &cfg,
            tls_connector.clone(),
            http_client.clone(),
            last_acked_seq.clone(),
            resume_seq,
        )
        .await;

        match result {
            Ok(SessionExit::Kicked(reason)) => {
                warn!(reason = %reason, "session was kicked by another connection");
                if cfg.exit_on_kick {
                    bail!("disconnected: {reason}");
                }
            }
            Ok(SessionExit::Fatal(msg)) => {
                bail!("fatal error from edge: {msg}");
            }
            Ok(SessionExit::Reconnect) => {
                // Connected cleanly earlier, reset backoff
                backoff_ms = cfg.reconnect_min_ms;
                warn!(backoff_ms, "connection lost, scheduling reconnect");
            }
            Err(e) => {
                warn!(error = %e, backoff_ms, "connect attempt failed, will retry");
            }
        }

        // Exponential backoff with small jitter
        let jitter: u64 = rand::thread_rng().gen_range(0..=250);
        sleep(Duration::from_millis(backoff_ms + jitter)).await;
        backoff_ms = (backoff_ms * 2).min(cfg.reconnect_max_ms);
    }
}

async fn run_single_session(
    cfg: &ConnectConfig,
    tls_connector: Option<tokio_rustls::TlsConnector>,
    http_client: HttpClient,
    last_acked_seq: Arc<AtomicU64>,
    resume_from_seq: Option<u64>,
) -> Result<SessionExit> {
    info!(relay = %cfg.relay, subdomain = %cfg.subdomain, target = %cfg.target, "connecting to edge relay");
    let tcp = timeout(Duration::from_secs(8), TcpStream::connect(&cfg.relay))
        .await
        .with_context(|| format!("TCP connect timed out to {}", cfg.relay))?
        .with_context(|| format!("TCP connect failed to {}", cfg.relay))?;
    let _ = tcp.set_nodelay(true);

    match tls_connector {
        Some(connector) => {
            let server_name = parse_server_name(&cfg.relay, cfg.server_name.as_deref())?;
            let tls_stream = timeout(Duration::from_secs(8), connector.connect(server_name, tcp))
                .await
                .context("TLS handshake timed out")?
                .context("TLS handshake failed")?;
            drive_stream(cfg, tls_stream, http_client, last_acked_seq, resume_from_seq).await
        }
        None => drive_stream(cfg, tcp, http_client, last_acked_seq, resume_from_seq).await,
    }
}

async fn drive_stream<S>(
    cfg: &ConnectConfig,
    stream: S,
    http_client: HttpClient,
    last_acked_seq: Arc<AtomicU64>,
    resume_from_seq: Option<u64>,
) -> Result<SessionExit>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);

    let hello = ClientFrame::Hello {
        protocol_version: PROTOCOL_VERSION,
        subdomain: cfg.subdomain.clone(),
        token: cfg.token.clone(),
        client_version: env!("CARGO_PKG_VERSION").to_string(),
        resume_from_seq,
    };
    timeout(Duration::from_secs(8), write_frame(&mut writer, &hello))
        .await
        .context("sending Hello timed out")??;

    // Wait for Welcome / Error within 8s
    let first: ServerFrame = timeout(Duration::from_secs(8), read_frame(&mut reader))
        .await
        .context("waiting for Welcome timed out")??;
    let hb_secs = match first {
        ServerFrame::Welcome {
            session_id,
            subdomain,
            public_url,
            replaced_session_id,
            heartbeat_interval_secs,
            pending_count,
        } => {
            println!(
                "pierlink connected | subdomain={subdomain} | url={public_url} | session={session_id} | pending={pending_count}{}",
                replaced_session_id
                    .as_deref()
                    .map(|old| format!(" | replaced_zombie={old}"))
                    .unwrap_or_default()
            );
            heartbeat_interval_secs.max(1).min(cfg.heartbeat_secs.max(1))
        }
        ServerFrame::Error { code, message } => {
            return Ok(SessionExit::Fatal(format!("{code}: {message}")));
        }
        other => {
            return Ok(SessionExit::Fatal(format!("unexpected welcome frame: {other:?}")));
        }
    };

    let (tx, mut rx) = mpsc::channel::<ClientFrame>(1024);

    // Writer loop with write timeout so silent TCP blackholes cannot stall writes forever
    let (writer_dead_tx, mut writer_dead_rx) = tokio::sync::oneshot::channel::<()>();
    let writer_task = tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            match timeout(Duration::from_secs(10), write_frame(&mut writer, &frame)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    warn!(error = %e, "failed writing frame to relay");
                    let _ = writer_dead_tx.send(());
                    break;
                }
                Err(_) => {
                    warn!("writing frame to relay timed out");
                    let _ = writer_dead_tx.send(());
                    break;
                }
            }
        }
    });

    // Heartbeat task
    let hb_tx = tx.clone();
    let hb_task = tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(hb_secs));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let ts_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            if hb_tx.send(ClientFrame::Ping { ts_ms }).await.is_err() {
                break;
            }
        }
    });

    let forward_timeout = Duration::from_millis(cfg.forward_timeout_ms);
    let read_idle_timeout = Duration::from_secs((hb_secs * 3).max(6));
    let mut last_recv = Instant::now();
    let mut watchdog = interval(Duration::from_secs(1));
    watchdog.tick().await;

    let exit = loop {
        tokio::select! {
            _ = &mut writer_dead_rx => {
                warn!("tunnel writer closed, triggering reconnect");
                break SessionExit::Reconnect;
            }
            _ = watchdog.tick() => {
                let idle = last_recv.elapsed();
                if idle > read_idle_timeout {
                    warn!(
                        idle_ms = idle.as_millis() as u64,
                        timeout_secs = read_idle_timeout.as_secs(),
                        "heartbeat pong timeout (silent TCP drop), reconnecting"
                    );
                    break SessionExit::Reconnect;
                }
            }
            frame_res = read_frame::<_, ServerFrame>(&mut reader) => {
                last_recv = Instant::now();
                match frame_res {
                    Ok(ServerFrame::WebhookDeliver {
                        event_id,
                        seq,
                        method,
                        path,
                        query,
                        headers,
                        body_b64,
                        received_at_ms: _,
                        replay,
                        attempt,
                    }) => {
                        let target = cfg.target.clone();
                        let client = http_client.clone();
                        let ack_tx = tx.clone();
                        let seq_tracker = last_acked_seq.clone();

                        tokio::spawn(async move {
                            let outcome = forward_webhook(
                                &client,
                                &target,
                                &event_id,
                                seq,
                                &method,
                                &path,
                                query.as_deref(),
                                &headers,
                                &body_b64,
                                replay,
                                attempt,
                                forward_timeout,
                            )
                            .await;

                            let tag = if replay { "REPLAY" } else { "LIVE" };
                            let status_disp = outcome
                                .status_code
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "ERR".into());
                            let suffix = outcome
                                .error
                                .as_deref()
                                .map(|e| format!(" | err={e}"))
                                .unwrap_or_default();
                            println!(
                                "[{tag}] seq={seq} #{attempt} {method} {path} -> {status_disp} ({}ms) id={event_id}{suffix}",
                                outcome.latency_ms
                            );

                            // Monotonic local cursor update
                            seq_tracker.fetch_max(seq, Ordering::Relaxed);

                            let _ = ack_tx
                                .send(ClientFrame::WebhookAck {
                                    event_id,
                                    status_code: outcome.status_code,
                                    error: outcome.error,
                                    latency_ms: outcome.latency_ms,
                                    resp_headers: outcome.resp_headers,
                                    resp_body_b64: outcome.resp_body_b64,
                                })
                                .await;
                        });
                    }
                    Ok(ServerFrame::Pong { .. }) => {}
                    Ok(ServerFrame::Kicked {
                        reason,
                        new_session_id,
                    }) => {
                        break SessionExit::Kicked(format!("{reason} (new_session={new_session_id})"));
                    }
                    Ok(ServerFrame::Error { code, message }) => {
                        error!(code = %code, message = %message, "edge sent error frame");
                        break SessionExit::Fatal(format!("{code}: {message}"));
                    }
                    Ok(ServerFrame::Welcome { .. }) => {}
                    Err(e) => {
                        warn!(error = %e, "edge connection closed");
                        break SessionExit::Reconnect;
                    }
                }
            }
        }
    };

    hb_task.abort();
    drop(tx);
    let _ = writer_task.await;
    Ok(exit)
}
