use anyhow::{bail, Context, Result};
use tunbay_proto::{
    DEFAULT_HEARTBEAT_INTERVAL_SECS, DEFAULT_HEARTBEAT_TIMEOUT_SECS, DEFAULT_MAX_BODY_BYTES,
    DEFAULT_RETENTION_SECS,
};
use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct EdgeConfig {
    pub ingress_addr: String,
    pub tunnel_addr: String,
    pub admin_addr: String,
    pub base_domain: String,
    pub public_scheme: String,
    pub public_port: Option<u16>,
    pub db_path: PathBuf,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub no_tls: bool,
    pub ingress_no_tls: bool,
    pub max_body_bytes: usize,
    pub retention_secs: i64,
    pub cleanup_interval_secs: u64,
    pub heartbeat_interval_secs: u64,
    pub heartbeat_timeout_secs: u64,
    pub live_ack_timeout_ms: u64,
    /// Optional fixed dev token required to register/connect (if unset, any non-empty token works
    /// and binds to the subdomain via SHA-256 hash on first connect).
    pub required_token: Option<String>,
    /// Optional bearer token for the admin HTTP API.
    pub admin_token: Option<String>,
}

impl EdgeConfig {
    pub fn from_args_and_env() -> Result<Self> {
        let mut cfg = Self {
            ingress_addr: env_or("TUNBAY_INGRESS_ADDR", "0.0.0.0:8443"),
            tunnel_addr: env_or("TUNBAY_TUNNEL_ADDR", "0.0.0.0:9443"),
            admin_addr: env_or("TUNBAY_ADMIN_ADDR", "0.0.0.0:9480"),
            base_domain: env_or("TUNBAY_BASE_DOMAIN", "localtest.me"),
            public_scheme: env_or("TUNBAY_PUBLIC_SCHEME", "https"),
            public_port: match env::var("TUNBAY_PUBLIC_PORT") {
                Ok(v) if v.trim().is_empty() || v.trim() == "0" => None,
                Ok(v) => Some(v.trim().parse().context("invalid TUNBAY_PUBLIC_PORT")?),
                Err(_) => Some(8443),
            },
            db_path: PathBuf::from(env_or("TUNBAY_DB_PATH", "./data/tunbay.db")),
            tls_cert: env::var("TUNBAY_TLS_CERT").ok().map(PathBuf::from),
            tls_key: env::var("TUNBAY_TLS_KEY").ok().map(PathBuf::from),
            no_tls: env::var("TUNBAY_NO_TLS")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            ingress_no_tls: env::var("TUNBAY_INGRESS_NO_TLS")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            max_body_bytes: env::var("TUNBAY_MAX_BODY_BYTES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_MAX_BODY_BYTES),
            retention_secs: env::var("TUNBAY_RETENTION_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_RETENTION_SECS),
            cleanup_interval_secs: env::var("TUNBAY_CLEANUP_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(60),
            heartbeat_interval_secs: env::var("TUNBAY_HEARTBEAT_INTERVAL_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_SECS),
            heartbeat_timeout_secs: env::var("TUNBAY_HEARTBEAT_TIMEOUT_SECS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_HEARTBEAT_TIMEOUT_SECS),
            live_ack_timeout_ms: env::var("TUNBAY_LIVE_ACK_TIMEOUT_MS")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(5_000),
            required_token: env::var("TUNBAY_REQUIRED_TOKEN").ok().filter(|s| !s.is_empty()),
            admin_token: env::var("TUNBAY_ADMIN_TOKEN").ok().filter(|s| !s.is_empty()),
        };

        let mut args = env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "-h" | "--help" => {
                    print_help();
                    std::process::exit(0);
                }
                "--ingress-addr" => cfg.ingress_addr = next_val(&mut args, &arg)?,
                "--tunnel-addr" => cfg.tunnel_addr = next_val(&mut args, &arg)?,
                "--admin-addr" => cfg.admin_addr = next_val(&mut args, &arg)?,
                "--base-domain" => cfg.base_domain = next_val(&mut args, &arg)?,
                "--public-scheme" => cfg.public_scheme = next_val(&mut args, &arg)?,
                "--public-port" => {
                    let v = next_val(&mut args, &arg)?;
                    cfg.public_port = if v.is_empty() || v == "0" {
                        None
                    } else {
                        Some(v.parse().context("invalid --public-port")?)
                    };
                }
                "--db-path" => cfg.db_path = PathBuf::from(next_val(&mut args, &arg)?),
                "--tls-cert" => cfg.tls_cert = Some(PathBuf::from(next_val(&mut args, &arg)?)),
                "--tls-key" => cfg.tls_key = Some(PathBuf::from(next_val(&mut args, &arg)?)),
                "--no-tls" => cfg.no_tls = true,
                "--ingress-no-tls" => cfg.ingress_no_tls = true,
                "--max-body-bytes" => {
                    cfg.max_body_bytes = next_val(&mut args, &arg)?
                        .parse()
                        .context("invalid --max-body-bytes")?;
                }
                "--retention-secs" => {
                    cfg.retention_secs = next_val(&mut args, &arg)?
                        .parse()
                        .context("invalid --retention-secs")?;
                }
                "--cleanup-interval-secs" => {
                    cfg.cleanup_interval_secs = next_val(&mut args, &arg)?
                        .parse()
                        .context("invalid --cleanup-interval-secs")?;
                }
                "--heartbeat-interval-secs" => {
                    cfg.heartbeat_interval_secs = next_val(&mut args, &arg)?
                        .parse()
                        .context("invalid --heartbeat-interval-secs")?;
                }
                "--heartbeat-timeout-secs" => {
                    cfg.heartbeat_timeout_secs = next_val(&mut args, &arg)?
                        .parse()
                        .context("invalid --heartbeat-timeout-secs")?;
                }
                "--live-ack-timeout-ms" => {
                    cfg.live_ack_timeout_ms = next_val(&mut args, &arg)?
                        .parse()
                        .context("invalid --live-ack-timeout-ms")?;
                }
                "--required-token" => cfg.required_token = Some(next_val(&mut args, &arg)?),
                "--admin-token" => cfg.admin_token = Some(next_val(&mut args, &arg)?),
                other => bail!("unknown argument: {other} (try --help)"),
            }
        }

        if cfg.no_tls {
            if env::var("TUNBAY_PUBLIC_SCHEME").is_err() && cfg.public_scheme == "https" {
                cfg.public_scheme = "http".into();
            }
        } else if cfg.tls_cert.is_none() || cfg.tls_key.is_none() {
            let default_cert = PathBuf::from("./certs/localtest.me.pem");
            let default_key = PathBuf::from("./certs/localtest.me-key.pem");
            if default_cert.exists() && default_key.exists() {
                cfg.tls_cert = Some(default_cert);
                cfg.tls_key = Some(default_key);
            } else {
                bail!(
                    "TLS cert/key not configured (expected --tls-cert/--tls-key or ./certs/localtest.me.pem). Run ./scripts/setup-certs.sh or pass --no-tls"
                );
            }
        }

        Ok(cfg)
    }

    pub fn public_url_for(&self, subdomain: &str) -> String {
        match (self.public_scheme.as_str(), self.public_port) {
            ("https", Some(443)) | ("http", Some(80)) | (_, None) => {
                format!("{}://{}.{}", self.public_scheme, subdomain, self.base_domain)
            }
            (scheme, Some(port)) => {
                format!("{scheme}://{subdomain}.{}:{port}", self.base_domain)
            }
        }
    }
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn next_val(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .with_context(|| format!("missing value for {flag}"))
}

fn print_help() {
    println!(
        "tunbay-edge — Tunbay v0.1 Webhook Edge Relay

OPTIONS:
  --ingress-addr <addr>            Webhook ingress bind address [default: 0.0.0.0:8443]
  --tunnel-addr <addr>             TLS/TCP tunnel bind address [default: 0.0.0.0:9443]
  --admin-addr <addr>              Admin/inspect HTTP API address [default: 0.0.0.0:9480]
  --base-domain <domain>           Wildcard base domain [default: localtest.me]
  --public-scheme <http|https>     Public URL scheme [default: https]
  --public-port <port>             Public URL port (0 to omit) [default: 8443]
  --db-path <path>                 SQLite database path [default: ./data/tunbay.db]
  --tls-cert <path>                TLS certificate PEM path
  --tls-key <path>                 TLS private key PEM path
  --no-tls                         Run ingress and tunnel without TLS (local debug only)
  --ingress-no-tls                 Serve plain HTTP on ingress (behind Caddy) while keeping TLS on tunnel
  --max-body-bytes <n>             Max webhook payload bytes [default: 524288]
  --retention-secs <n>             Event retention TTL seconds [default: 86400]
  --cleanup-interval-secs <n>      Background expiry cleanup interval [default: 60]
  --heartbeat-interval-secs <n>    Advertised heartbeat interval [default: 5]
  --heartbeat-timeout-secs <n>     Idle session eviction timeout [default: 15]
  --live-ack-timeout-ms <n>        Live forward ACK wait before buffering [default: 5000]
  --required-token <token>         Optional shared token required for all clients
  --admin-token <token>            Optional Bearer token for Admin API
  -h, --help                       Show this help message"
    );
}
