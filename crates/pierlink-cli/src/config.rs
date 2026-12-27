use anyhow::{bail, Context, Result};
use pierlink_proto::DEFAULT_HEARTBEAT_INTERVAL_SECS;
use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub enum Command {
    Connect(ConnectConfig),
    Events(EventsConfig),
    Replay(ReplayConfig),
    Status(AdminBaseConfig),
    Mcp(McpConfig),
}

#[derive(Debug, Clone)]
pub struct McpConfig {
    pub admin: AdminBaseConfig,
    pub subdomain: Option<String>,
    pub read_only: bool,
    pub redact_headers: bool,
    pub max_body_chars: usize,
}

#[derive(Debug, Clone)]
pub struct ConnectConfig {
    pub relay: String,
    pub subdomain: String,
    pub token: String,
    pub target: String,
    pub ca_cert: Option<PathBuf>,
    pub server_name: Option<String>,
    pub insecure_skip_verify: bool,
    pub no_tls: bool,
    pub heartbeat_secs: u64,
    pub reconnect_min_ms: u64,
    pub reconnect_max_ms: u64,
    pub forward_timeout_ms: u64,
    pub exit_on_kick: bool,
}

#[derive(Debug, Clone)]
pub struct AdminBaseConfig {
    pub admin_url: String,
    pub admin_token: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EventsConfig {
    pub admin: AdminBaseConfig,
    pub subdomain: Option<String>,
    pub status: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone)]
pub struct ReplayConfig {
    pub admin: AdminBaseConfig,
    pub event_id: String,
}

pub fn parse_args() -> Result<Command> {
    let mut args = env::args().skip(1);
    let Some(sub) = args.next() else {
        print_help();
        std::process::exit(1);
    };

    match sub.as_str() {
        "-h" | "--help" | "help" => {
            print_help();
            std::process::exit(0);
        }
        "connect" => parse_connect(&mut args),
        "events" => parse_events(&mut args),
        "replay" => parse_replay(&mut args),
        "status" => parse_status(&mut args),
        "mcp" => parse_mcp(&mut args),
        other => bail!("unknown subcommand '{other}' (expected: connect, events, replay, status, mcp)"),
    }
}

fn parse_connect(args: &mut impl Iterator<Item = String>) -> Result<Command> {
    let mut cfg = ConnectConfig {
        relay: env_or("PIERLINK_RELAY", "127.0.0.1:9443"),
        subdomain: env::var("PIERLINK_SUBDOMAIN").unwrap_or_default(),
        token: env_or("PIERLINK_TOKEN", "dev-token"),
        target: env_or("PIERLINK_TARGET", "http://127.0.0.1:3000"),
        ca_cert: env::var("PIERLINK_CA_CERT").ok().map(PathBuf::from),
        server_name: env::var("PIERLINK_SERVER_NAME").ok().filter(|s| !s.is_empty()),
        insecure_skip_verify: env_bool("PIERLINK_INSECURE_SKIP_VERIFY"),
        no_tls: env_bool("PIERLINK_NO_TLS"),
        heartbeat_secs: env::var("PIERLINK_HEARTBEAT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(DEFAULT_HEARTBEAT_INTERVAL_SECS),
        reconnect_min_ms: 500,
        reconnect_max_ms: 10_000,
        forward_timeout_ms: 10_000,
        exit_on_kick: true,
    };

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "--relay" => cfg.relay = next_val(args, &arg)?,
            "--subdomain" => cfg.subdomain = next_val(args, &arg)?,
            "--token" => cfg.token = next_val(args, &arg)?,
            "--target" => cfg.target = next_val(args, &arg)?,
            "--ca-cert" => cfg.ca_cert = Some(PathBuf::from(next_val(args, &arg)?)),
            "--server-name" => cfg.server_name = Some(next_val(args, &arg)?),
            "--insecure-skip-verify" => cfg.insecure_skip_verify = true,
            "--no-tls" => cfg.no_tls = true,
            "--heartbeat-secs" => {
                cfg.heartbeat_secs = next_val(args, &arg)?
                    .parse()
                    .context("invalid --heartbeat-secs")?;
            }
            "--reconnect-min-ms" => {
                cfg.reconnect_min_ms = next_val(args, &arg)?
                    .parse()
                    .context("invalid --reconnect-min-ms")?;
            }
            "--reconnect-max-ms" => {
                cfg.reconnect_max_ms = next_val(args, &arg)?
                    .parse()
                    .context("invalid --reconnect-max-ms")?;
            }
            "--forward-timeout-ms" => {
                cfg.forward_timeout_ms = next_val(args, &arg)?
                    .parse()
                    .context("invalid --forward-timeout-ms")?;
            }
            "--no-exit-on-kick" => cfg.exit_on_kick = false,
            other => bail!("unknown flag for connect: {other}"),
        }
    }

    if cfg.subdomain.trim().is_empty() {
        bail!("--subdomain is required (or set PIERLINK_SUBDOMAIN)");
    }
    Ok(Command::Connect(cfg))
}

fn parse_events(args: &mut impl Iterator<Item = String>) -> Result<Command> {
    let mut cfg = EventsConfig {
        admin: default_admin(),
        subdomain: None,
        status: None,
        limit: 20,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "--admin-url" => cfg.admin.admin_url = next_val(args, &arg)?,
            "--admin-token" => cfg.admin.admin_token = Some(next_val(args, &arg)?),
            "--subdomain" => cfg.subdomain = Some(next_val(args, &arg)?),
            "--status" => cfg.status = Some(next_val(args, &arg)?),
            "--limit" => {
                cfg.limit = next_val(args, &arg)?.parse().context("invalid --limit")?;
            }
            other => bail!("unknown flag for events: {other}"),
        }
    }
    Ok(Command::Events(cfg))
}

fn parse_replay(args: &mut impl Iterator<Item = String>) -> Result<Command> {
    let mut admin = default_admin();
    let mut event_id: Option<String> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "--admin-url" => admin.admin_url = next_val(args, &arg)?,
            "--admin-token" => admin.admin_token = Some(next_val(args, &arg)?),
            other if other.starts_with('-') => bail!("unknown flag for replay: {other}"),
            id => event_id = Some(id.to_string()),
        }
    }
    let Some(event_id) = event_id else {
        bail!("usage: pierlink replay <event_id> [--admin-url <url>]");
    };
    Ok(Command::Replay(ReplayConfig { admin, event_id }))
}

fn parse_status(args: &mut impl Iterator<Item = String>) -> Result<Command> {
    let mut admin = default_admin();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "--admin-url" => admin.admin_url = next_val(args, &arg)?,
            "--admin-token" => admin.admin_token = Some(next_val(args, &arg)?),
            other => bail!("unknown flag for status: {other}"),
        }
    }
    Ok(Command::Status(admin))
}

fn parse_mcp(args: &mut impl Iterator<Item = String>) -> Result<Command> {
    let mut cfg = McpConfig {
        admin: default_admin(),
        subdomain: env::var("PIERLINK_SUBDOMAIN")
            .ok()
            .filter(|s| !s.trim().is_empty()),
        read_only: env_bool("PIERLINK_MCP_READ_ONLY"),
        redact_headers: true,
        max_body_chars: 16_384,
    };
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                std::process::exit(0);
            }
            "--admin-url" => cfg.admin.admin_url = next_val(args, &arg)?,
            "--admin-token" => cfg.admin.admin_token = Some(next_val(args, &arg)?),
            "--subdomain" => cfg.subdomain = Some(next_val(args, &arg)?),
            "--read-only" => cfg.read_only = true,
            "--no-redact" => cfg.redact_headers = false,
            "--max-body-chars" => {
                cfg.max_body_chars = next_val(args, &arg)?
                    .parse()
                    .context("invalid --max-body-chars")?;
            }
            other => bail!("unknown flag for mcp: {other}"),
        }
    }
    Ok(Command::Mcp(cfg))
}

fn default_admin() -> AdminBaseConfig {
    AdminBaseConfig {
        admin_url: env_or("PIERLINK_ADMIN_URL", "http://127.0.0.1:9480"),
        admin_token: env::var("PIERLINK_ADMIN_TOKEN").ok().filter(|s| !s.is_empty()),
    }
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_bool(key: &str) -> bool {
    env::var(key)
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
}

fn next_val(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String> {
    args.next()
        .with_context(|| format!("missing value for {flag}"))
}

fn print_help() {
    println!(
        "pierlink — Pierlink v0.1 Webhook Tunnel CLI

USAGE:
  pierlink connect --subdomain <name> [OPTIONS]
  pierlink events [--subdomain <name>] [--status all|pending|delivered|failed] [--limit 20]
  pierlink replay <event_id> [--admin-url <url>]
  pierlink status [--admin-url <url>]
  pierlink mcp [--admin-url <url>] [--subdomain <name>] [--read-only] [--no-redact]

CONNECT OPTIONS:
  --relay <host:port>              Edge tunnel address [default: 127.0.0.1:9443]
  --subdomain <name>               Subdomain to bind/take over (required)
  --token <token>                  Auth token [default: dev-token]
  --target <url>                   Local HTTP webhook receiver [default: http://127.0.0.1:3000]
  --ca-cert <path>                 Custom CA PEM (e.g. mkcert rootCA.pem)
  --server-name <name>             TLS SNI hostname override [default: host from --relay]
  --insecure-skip-verify           Skip TLS certificate verification (local dev only)
  --no-tls                         Disable TLS (local debug only)
  --heartbeat-secs <n>             Ping interval seconds [default: 5]
  --reconnect-min-ms <n>           Initial reconnect backoff ms [default: 500]
  --reconnect-max-ms <n>           Max reconnect backoff ms [default: 10000]
  --forward-timeout-ms <n>         Local HTTP target timeout ms [default: 10000]
  --no-exit-on-kick                Keep retrying if replaced by another session

MCP OPTIONS (stdio server for AI assistants):
  --admin-url <url>                Edge admin/inspect API URL [default: http://127.0.0.1:9480]
  --admin-token <token>            Optional Bearer token for admin API
  --subdomain <name>               Optional default subdomain filter
  --read-only                      Disable write tools (replay_event, replay_pending)
  --no-redact                      Do not redact sensitive HTTP headers (redaction is ON by default)
  --max-body-chars <n>             Truncate UTF-8 event bodies beyond n chars [default: 16384]"
    );
}
