mod client;
mod config;
mod forward;
mod mcp;
mod tls;

use anyhow::Result;
use config::{parse_args, Command};
use forward::{admin_request, new_http_client};
use http::Method;
use pierlink_proto::{EventSummaryDto, ReplayResponse, SessionSummaryDto};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<()> {
    let cmd = parse_args()?;
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,pierlink_cli=info"));

    if matches!(cmd, Command::Mcp(_)) {
        // stdio MCP reserves stdout exclusively for JSON-RPC messages.
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .with_ansi(false)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }

    match cmd {
        Command::Connect(cfg) => client::run_connect_loop(cfg).await,
        Command::Mcp(cfg) => mcp::run_mcp_stdio(cfg).await,
        Command::Events(cfg) => {
            let client = new_http_client();
            let base = cfg.admin.admin_url.trim_end_matches('/');
            let mut qs = vec![format!("limit={}", cfg.limit)];
            if let Some(sub) = cfg.subdomain {
                qs.push(format!("subdomain={sub}"));
            }
            if let Some(st) = cfg.status {
                qs.push(format!("status={st}"));
            }
            let url = format!("{base}/api/events?{}", qs.join("&"));
            let (_, body) = admin_request(
                &client,
                Method::GET,
                &url,
                cfg.admin.admin_token.as_deref(),
            )
            .await?;
            let events: Vec<EventSummaryDto> = serde_json::from_str(&body)?;
            if events.is_empty() {
                println!("no events recorded");
                return Ok(());
            }
            println!(
                "{:<36}  {:<12}  {:>4}  {:<9}  {:>4}  {:<6}  {}",
                "EVENT_ID", "SUBDOMAIN", "SEQ", "STATUS", "CODE", "METHOD", "PATH"
            );
            for ev in events {
                let code = ev
                    .last_status_code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "-".into());
                println!(
                    "{:<36}  {:<12}  {:>4}  {:<9}  {:>4}  {:<6}  {}",
                    ev.event_id, ev.subdomain, ev.seq, ev.status, code, ev.method, ev.path
                );
            }
            Ok(())
        }
        Command::Replay(cfg) => {
            let client = new_http_client();
            let base = cfg.admin.admin_url.trim_end_matches('/');
            let url = format!("{base}/api/events/{}/replay", cfg.event_id);
            let (_, body) = admin_request(
                &client,
                Method::POST,
                &url,
                cfg.admin.admin_token.as_deref(),
            )
            .await?;
            let res: ReplayResponse = serde_json::from_str(&body)?;
            println!(
                "replay {} | subdomain={} | dispatched={} | status={}",
                res.event_id, res.subdomain, res.dispatched, res.status
            );
            Ok(())
        }
        Command::Status(admin) => {
            let client = new_http_client();
            let base = admin.admin_url.trim_end_matches('/');
            let url = format!("{base}/api/sessions");
            let (_, body) =
                admin_request(&client, Method::GET, &url, admin.admin_token.as_deref()).await?;
            let sessions: Vec<SessionSummaryDto> = serde_json::from_str(&body)?;
            if sessions.is_empty() {
                println!("no active sessions");
                return Ok(());
            }
            println!(
                "{:<36}  {:<14}  {:>7}  {}",
                "SESSION_ID", "SUBDOMAIN", "PENDING", "REMOTE"
            );
            for s in sessions {
                println!(
                    "{:<36}  {:<14}  {:>7}  {}",
                    s.session_id, s.subdomain, s.pending_events, s.remote_addr
                );
            }
            Ok(())
        }
    }
}
