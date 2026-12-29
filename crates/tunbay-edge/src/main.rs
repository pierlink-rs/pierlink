mod admin;
mod config;
mod ingress;
mod registry;
mod store;
mod tls;
mod tunnel;

use anyhow::Result;
use chrono::Utc;
use config::EdgeConfig;
use rand::RngCore;
use registry::SessionRegistry;
use std::io::IsTerminal;
use std::sync::Arc;
use std::time::Duration;
use store::EventStore;
use tokio::time::interval;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

pub fn new_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,tunbay_edge=debug"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(std::io::stdout().is_terminal())
        .init();

    let cfg = Arc::new(EdgeConfig::from_args_and_env()?);
    let store = EventStore::open(&cfg.db_path)?;
    let registry = SessionRegistry::new();

    let tls_acceptor = if cfg.no_tls {
        warn!("running with --no-tls (local debug mode only)");
        None
    } else {
        let cert = cfg.tls_cert.as_deref().expect("validated cert path");
        let key = cfg.tls_key.as_deref().expect("validated key path");
        info!(cert = %cert.display(), key = %key.display(), "loaded TLS certificate");
        Some(tls::build_tls_acceptor(cert, key)?)
    };

    let tunnel_tls = tls_acceptor.clone();
    let ingress_tls = if cfg.ingress_no_tls {
        None
    } else {
        tls_acceptor
    };

    info!(
        db_path = %cfg.db_path.display(),
        max_body_bytes = cfg.max_body_bytes,
        retention_secs = cfg.retention_secs,
        ingress_tls = ingress_tls.is_some(),
        tunnel_tls = tunnel_tls.is_some(),
        "tunbay-edge starting"
    );

    // Background expired event retention cleaner
    let cleaner_store = store.clone();
    let cleanup_secs = cfg.cleanup_interval_secs.max(5);
    tokio::spawn(async move {
        let mut ticker = interval(Duration::from_secs(cleanup_secs));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let now = Utc::now().timestamp_millis();
            match cleaner_store.purge_expired(now) {
                Ok(n) if n > 0 => info!(deleted = n, "purged expired webhook events"),
                Ok(_) => {}
                Err(e) => warn!(error = %e, "expired event purge failed"),
            }
        }
    });

    let tunnel_fut = tunnel::run_tunnel_server(
        cfg.clone(),
        store.clone(),
        registry.clone(),
        tunnel_tls,
    );
    let ingress_fut = ingress::run_ingress_server(
        cfg.clone(),
        store.clone(),
        registry.clone(),
        ingress_tls,
    );
    let admin_fut = admin::run_admin_server(cfg.clone(), store.clone(), registry.clone());

    tokio::select! {
        res = tunnel_fut => res?,
        res = ingress_fut => res?,
        res = admin_fut => res?,
        _ = shutdown_signal() => {
            info!("shutdown signal received, exiting tunbay-edge");
        }
    }

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(e) => {
                warn!(error = %e, "failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}
