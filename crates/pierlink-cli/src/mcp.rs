use crate::config::McpConfig;
use crate::forward::{admin_request, new_http_client, HttpClient};
use anyhow::{bail, Context, Result};
use http::Method;
use pierlink_proto::{
    is_hop_by_hop_header, validate_subdomain, EventDetailDto, EventSummaryDto, HeaderPair,
    ReplayResponse, SessionSummaryDto,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tracing::{debug, info};

const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const DEFAULT_PROTOCOL_VERSION: &str = "2025-03-26";
const REDACTED_VALUE: &str = "[REDACTED]";

const SENSITIVE_HEADER_EXACT: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "x-auth-token",
    "x-access-token",
    "x-admin-token",
    "x-pierlink-token",
    "stripe-signature",
    "x-hub-signature",
    "x-hub-signature-256",
    "x-slack-signature",
    "x-webhook-signature",
    "x-webhook-secret",
    "x-shopify-hmac-sha256",
    "x-twilio-signature",
    "x-gitlab-token",
    "svix-signature",
    "webhook-signature",
];

const SENSITIVE_HEADER_SUBSTRINGS: &[&str] = &[
    "authorization",
    "token",
    "secret",
    "signature",
    "api-key",
    "apikey",
    "password",
    "credential",
    "hmac",
    "cookie",
];

pub struct McpServer {
    cfg: McpConfig,
    http: HttpClient,
}

impl McpServer {
    pub fn new(cfg: McpConfig) -> Self {
        Self {
            cfg,
            http: new_http_client(),
        }
    }

    pub async fn handle_line(&self, line: &str) -> Option<Value> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                return Some(json_rpc_error(
                    Value::Null,
                    -32700,
                    &format!("parse error: {e}"),
                ));
            }
        };

        let Some(obj) = req.as_object() else {
            return Some(json_rpc_error(
                Value::Null,
                -32600,
                "invalid request: expected JSON object",
            ));
        };

        if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            return Some(json_rpc_error(
                id,
                -32600,
                "invalid request: jsonrpc must be '2.0'",
            ));
        }

        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            let id = obj.get("id").cloned().unwrap_or(Value::Null);
            return Some(json_rpc_error(id, -32600, "invalid request: missing method"));
        };

        // Notifications have no `id` and must not receive a response.
        let Some(id) = obj.get("id").cloned() else {
            debug!(method = %method, "received MCP notification");
            return None;
        };

        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));

        match method {
            "initialize" => Some(self.handle_initialize(id, &params)),
            "ping" => Some(json_rpc_ok(id, json!({}))),
            "tools/list" => Some(json_rpc_ok(id, json!({ "tools": self.tool_definitions() }))),
            "tools/call" => Some(self.handle_tool_call(id, &params).await),
            "resources/list" => Some(json_rpc_ok(
                id,
                json!({
                    "resources": [{
                        "uri": "pierlink://sessions",
                        "name": "Active Pierlink Sessions",
                        "description": "Currently connected tunnel sessions and pending event counts",
                        "mimeType": "application/json"
                    }]
                }),
            )),
            "resources/templates/list" => Some(json_rpc_ok(
                id,
                json!({
                    "resourceTemplates": [{
                        "uriTemplate": "pierlink://events/{event_id}",
                        "name": "Pierlink Webhook Event Detail",
                        "description": "Detailed webhook headers and body (sensitive headers redacted by default)",
                        "mimeType": "application/json"
                    }]
                }),
            )),
            "resources/read" => Some(self.handle_resource_read(id, &params).await),
            other => Some(json_rpc_error(
                id,
                -32601,
                &format!("method not found: {other}"),
            )),
        }
    }

    fn handle_initialize(&self, id: Value, params: &Value) -> Value {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_PROTOCOL_VERSION);
        let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
            requested
        } else {
            DEFAULT_PROTOCOL_VERSION
        };
        json_rpc_ok(
            id,
            json!({
                "protocolVersion": negotiated,
                "capabilities": {
                    "tools": {},
                    "resources": {}
                },
                "serverInfo": {
                    "name": "pierlink",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        )
    }

    fn tool_definitions(&self) -> Vec<Value> {
        let mut tools = vec![
            json!({
                "name": "list_sessions",
                "description": "List active Pierlink tunnel sessions and pending buffered event counts.",
                "inputSchema": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "list_events",
                "description": "List recent webhook events recorded by pierlink-edge.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "subdomain": {
                            "type": "string",
                            "description": "Optional subdomain filter (defaults to CLI --subdomain if configured)."
                        },
                        "status": {
                            "type": "string",
                            "enum": ["all", "pending", "delivered", "failed"],
                            "description": "Optional delivery status filter."
                        },
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 200,
                            "default": 20,
                            "description": "Maximum number of events to return."
                        }
                    },
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "get_event",
                "description": "Fetch full details (headers and body) for a single webhook event. Sensitive headers are redacted by default.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "event_id": {
                            "type": "string",
                            "description": "The webhook event ID returned by list_events."
                        }
                    },
                    "required": ["event_id"],
                    "additionalProperties": false
                }
            }),
            json!({
                "name": "build_curl",
                "description": "Generate a reproducible curl command for a recorded webhook event. Sensitive headers are redacted by default.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "event_id": {
                            "type": "string",
                            "description": "The webhook event ID."
                        },
                        "target_url": {
                            "type": "string",
                            "description": "Optional target base URL (e.g. http://127.0.0.1:3000). Defaults to reconstructing from the event Host header."
                        }
                    },
                    "required": ["event_id"],
                    "additionalProperties": false
                }
            }),
        ];

        if !self.cfg.read_only {
            tools.push(json!({
                "name": "replay_event",
                "description": "Replay a single webhook event to its connected tunnel client (or queue it as pending if offline).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "event_id": {
                            "type": "string",
                            "description": "The webhook event ID to replay."
                        }
                    },
                    "required": ["event_id"],
                    "additionalProperties": false
                }
            }));
            tools.push(json!({
                "name": "replay_pending",
                "description": "Batch replay pending (and optionally failed) webhook events for a subdomain.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "subdomain": {
                            "type": "string",
                            "description": "Target subdomain (required unless CLI --subdomain is configured)."
                        },
                        "include_failed": {
                            "type": "boolean",
                            "default": false,
                            "description": "Also replay events in 'failed' status."
                        }
                    },
                    "additionalProperties": false
                }
            }));
        }

        tools
    }

    async fn handle_tool_call(&self, id: Value, params: &Value) -> Value {
        let Some(name) = params.get("name").and_then(Value::as_str) else {
            return json_rpc_error(id, -32602, "invalid params: missing tool name");
        };
        let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

        let result = match name {
            "list_sessions" => self.tool_list_sessions().await,
            "list_events" => self.tool_list_events(&args).await,
            "get_event" => self.tool_get_event(&args).await,
            "build_curl" => self.tool_build_curl(&args).await,
            "replay_event" => {
                if self.cfg.read_only {
                    Err(anyhow::anyhow!(
                        "replay_event is disabled because pierlink mcp is running in --read-only mode"
                    ))
                } else {
                    self.tool_replay_event(&args).await
                }
            }
            "replay_pending" => {
                if self.cfg.read_only {
                    Err(anyhow::anyhow!(
                        "replay_pending is disabled because pierlink mcp is running in --read-only mode"
                    ))
                } else {
                    self.tool_replay_pending(&args).await
                }
            }
            other => {
                return json_rpc_error(id, -32602, &format!("unknown tool: {other}"));
            }
        };

        match result {
            Ok(text) => json_rpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": false
                }),
            ),
            Err(e) => json_rpc_ok(
                id,
                json!({
                    "content": [{ "type": "text", "text": e.to_string() }],
                    "isError": true
                }),
            ),
        }
    }

    async fn handle_resource_read(&self, id: Value, params: &Value) -> Value {
        let Some(uri) = params.get("uri").and_then(Value::as_str) else {
            return json_rpc_error(id, -32602, "invalid params: missing resource uri");
        };

        let result = if uri == "pierlink://sessions" {
            self.tool_list_sessions().await
        } else if let Some(event_id) = uri.strip_prefix("pierlink://events/") {
            self.fetch_event_json(event_id).await
        } else {
            return json_rpc_error(id, -32002, &format!("resource not found: {uri}"));
        };

        match result {
            Ok(text) => json_rpc_ok(
                id,
                json!({
                    "contents": [{
                        "uri": uri,
                        "mimeType": "application/json",
                        "text": text
                    }]
                }),
            ),
            Err(e) => json_rpc_error(id, -32002, &e.to_string()),
        }
    }

    fn admin_base(&self) -> &str {
        self.cfg.admin.admin_url.trim_end_matches('/')
    }

    async fn admin_get(&self, path: &str) -> Result<String> {
        let url = format!("{}{path}", self.admin_base());
        let (_, body) = admin_request(
            &self.http,
            Method::GET,
            &url,
            self.cfg.admin.admin_token.as_deref(),
        )
        .await?;
        Ok(body)
    }

    async fn admin_post(&self, path: &str) -> Result<String> {
        let url = format!("{}{path}", self.admin_base());
        let (_, body) = admin_request(
            &self.http,
            Method::POST,
            &url,
            self.cfg.admin.admin_token.as_deref(),
        )
        .await?;
        Ok(body)
    }

    async fn tool_list_sessions(&self) -> Result<String> {
        let body = self.admin_get("/api/sessions").await?;
        let sessions: Vec<SessionSummaryDto> =
            serde_json::from_str(&body).context("failed parsing sessions response")?;
        Ok(serde_json::to_string_pretty(&sessions)?)
    }

    async fn tool_list_events(&self, args: &Value) -> Result<String> {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .unwrap_or(20)
            .clamp(1, 200);
        let mut qs = vec![format!("limit={limit}")];

        let subdomain = args
            .get("subdomain")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or(self.cfg.subdomain.as_deref());
        if let Some(sub) = subdomain {
            qs.push(format!("subdomain={}", percent_encode_component(sub.trim())));
        }

        if let Some(status) = args.get("status").and_then(Value::as_str) {
            if !matches!(status, "all" | "pending" | "delivered" | "failed") {
                bail!("invalid status '{status}' (expected: all, pending, delivered, failed)");
            }
            qs.push(format!("status={status}"));
        }

        let path = format!("/api/events?{}", qs.join("&"));
        let body = self.admin_get(&path).await?;
        let events: Vec<EventSummaryDto> =
            serde_json::from_str(&body).context("failed parsing events response")?;
        Ok(serde_json::to_string_pretty(&events)?)
    }

    async fn fetch_event_detail(&self, raw_id: &str) -> Result<EventDetailDto> {
        let event_id = validate_event_id(raw_id)?;
        let body = self.admin_get(&format!("/api/events/{event_id}")).await?;
        serde_json::from_str(&body).context("failed parsing event detail response")
    }

    async fn fetch_event_json(&self, raw_id: &str) -> Result<String> {
        let mut detail = self.fetch_event_detail(raw_id).await?;
        if self.cfg.redact_headers {
            detail.headers = redact_headers(&detail.headers);
        }

        let mut body_truncated = false;
        let body_utf8 = detail.body_utf8.map(|text| {
            let max = self.cfg.max_body_chars;
            if max > 0 && text.chars().count() > max {
                body_truncated = true;
                let mut out: String = text.chars().take(max).collect();
                out.push_str("…[truncated]");
                out
            } else {
                text
            }
        });

        let payload = json!({
            "event": detail.summary,
            "headers": detail.headers,
            "headers_redacted": self.cfg.redact_headers,
            "body_utf8": body_utf8,
            "body_truncated": body_truncated,
            "body_size": detail.summary.body_size,
        });
        Ok(serde_json::to_string_pretty(&payload)?)
    }

    async fn tool_get_event(&self, args: &Value) -> Result<String> {
        let raw_id = args
            .get("event_id")
            .and_then(Value::as_str)
            .context("missing required argument: event_id")?;
        self.fetch_event_json(raw_id).await
    }

    async fn tool_build_curl(&self, args: &Value) -> Result<String> {
        let raw_id = args
            .get("event_id")
            .and_then(Value::as_str)
            .context("missing required argument: event_id")?;
        let detail = self.fetch_event_detail(raw_id).await?;
        let target_override = args
            .get("target_url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Ok(build_curl_command(
            &detail,
            target_override,
            self.cfg.redact_headers,
        ))
    }

    async fn tool_replay_event(&self, args: &Value) -> Result<String> {
        let raw_id = args
            .get("event_id")
            .and_then(Value::as_str)
            .context("missing required argument: event_id")?;
        let event_id = validate_event_id(raw_id)?;
        let body = self
            .admin_post(&format!("/api/events/{event_id}/replay"))
            .await?;
        let res: ReplayResponse =
            serde_json::from_str(&body).context("failed parsing replay response")?;
        Ok(serde_json::to_string_pretty(&res)?)
    }

    async fn tool_replay_pending(&self, args: &Value) -> Result<String> {
        let raw_sub = args
            .get("subdomain")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or(self.cfg.subdomain.as_deref())
            .context("missing required argument: subdomain (or configure --subdomain)")?;
        let subdomain = validate_subdomain(raw_sub).map_err(|e| anyhow::anyhow!(e))?;
        let include_failed = args
            .get("include_failed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let path = format!("/api/subdomains/{subdomain}/replay-pending?include_failed={include_failed}");
        let body = self.admin_post(&path).await?;
        let parsed: Value =
            serde_json::from_str(&body).unwrap_or_else(|_| json!({ "raw": body }));
        Ok(serde_json::to_string_pretty(&parsed)?)
    }
}

pub async fn run_mcp_stdio(cfg: McpConfig) -> Result<()> {
    info!(
        admin_url = %cfg.admin.admin_url,
        subdomain = ?cfg.subdomain,
        read_only = cfg.read_only,
        redact_headers = cfg.redact_headers,
        "starting pierlink MCP stdio server"
    );

    let server = McpServer::new(cfg);
    let mut reader = BufReader::new(tokio::io::stdin());
    let mut stdout = tokio::io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let n = reader
            .read_line(&mut line)
            .await
            .context("failed reading from stdin")?;
        if n == 0 {
            break;
        }
        if let Some(resp) = server.handle_line(&line).await {
            let encoded = serde_json::to_string(&resp)?;
            stdout.write_all(encoded.as_bytes()).await?;
            stdout.write_all(b"\n").await?;
            stdout.flush().await?;
        }
    }

    Ok(())
}

pub fn is_sensitive_header(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if SENSITIVE_HEADER_EXACT.contains(&lower.as_str()) {
        return true;
    }
    SENSITIVE_HEADER_SUBSTRINGS
        .iter()
        .any(|needle| lower.contains(needle))
}

pub fn redact_headers(headers: &[HeaderPair]) -> Vec<HeaderPair> {
    headers
        .iter()
        .map(|(k, v)| {
            if is_sensitive_header(k) {
                (k.clone(), REDACTED_VALUE.to_string())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

pub fn build_curl_command(
    detail: &EventDetailDto,
    target_base_override: Option<&str>,
    redact: bool,
) -> String {
    let base = if let Some(override_url) = target_base_override {
        override_url.trim_end_matches('/').to_string()
    } else if let Some((_, host)) = detail
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("host"))
    {
        format!("https://{host}")
    } else {
        "http://127.0.0.1:3000".to_string()
    };

    let rel_path = if detail.summary.path.starts_with('/') {
        detail.summary.path.clone()
    } else {
        format!("/{}", detail.summary.path)
    };
    let full_url = match detail.summary.query.as_deref().filter(|q| !q.is_empty()) {
        Some(q) => format!("{base}{rel_path}?{q}"),
        None => format!("{base}{rel_path}"),
    };

    let headers = if redact {
        redact_headers(&detail.headers)
    } else {
        detail.headers.clone()
    };

    let mut parts = vec![format!(
        "curl -X {} {}",
        shell_quote(&detail.summary.method),
        shell_quote(&full_url)
    )];
    for (k, v) in headers {
        if is_hop_by_hop_header(&k) || k.to_ascii_lowercase().starts_with("x-pierlink-") {
            continue;
        }
        parts.push(format!("-H {}", shell_quote(&format!("{k}: {v}"))));
    }
    if let Some(body) = detail.body_utf8.as_deref().filter(|b| !b.is_empty()) {
        parts.push(format!("--data-raw {}", shell_quote(body)));
    }
    parts.join(" \\\n  ")
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn validate_event_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        bail!("invalid event_id '{trimmed}'");
    }
    Ok(trimmed.to_string())
}

fn percent_encode_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn json_rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn json_rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AdminBaseConfig;
    use hyper::body::Incoming;
    use hyper::server::conn::http1;
    use hyper::service::service_fn;
    use hyper::{Request, Response, StatusCode};
    use hyper_util::rt::TokioIo;
    use http_body_util::Full;
    use bytes::Bytes;
    use pierlink_proto::{EventStatus, EventSummaryDto};
    use tokio::net::TcpListener;

    fn sample_detail() -> EventDetailDto {
        EventDetailDto {
            summary: EventSummaryDto {
                event_id: "evt-123".into(),
                subdomain: "demo".into(),
                seq: 7,
                method: "POST".into(),
                path: "/webhooks/stripe".into(),
                query: Some("live=1".into()),
                body_size: 27,
                status: EventStatus::Delivered,
                attempts: 1,
                received_at_ms: 1_700_000_000_000,
                expires_at_ms: 1_700_086_400_000,
                last_status_code: Some(200),
                last_error: None,
                last_latency_ms: Some(12),
                delivered_at_ms: Some(1_700_000_000_012),
            },
            headers: vec![
                ("host".into(), "demo.localtest.me:8443".into()),
                ("content-type".into(), "application/json".into()),
                ("authorization".into(), "Bearer super-secret".into()),
                ("stripe-signature".into(), "t=123,v1=deadbeef".into()),
                ("x-api-key".into(), "ak_live_999".into()),
                ("cookie".into(), "sid=abc".into()),
                ("x-custom-secret".into(), "my-secret".into()),
                ("x-request-id".into(), "req-42".into()),
            ],
            body_b64: "eyJ0eXBlIjoiaW52b2ljZS5wYWlkIn0=".into(),
            body_utf8: Some("{\"type\":\"invoice.paid\"}".into()),
        }
    }

    async fn spawn_mock_admin() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let detail_json = serde_json::to_string(&sample_detail()).unwrap();

        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let detail_json = detail_json.clone();
                tokio::spawn(async move {
                    let io = TokioIo::new(stream);
                    let svc = service_fn(move |req: Request<Incoming>| {
                        let detail_json = detail_json.clone();
                        async move {
                            let path = req.uri().path();
                            let (status, body) = match (req.method(), path) {
                                (&Method::GET, "/api/sessions") => (
                                    StatusCode::OK,
                                    r#"[{"session_id":"s1","subdomain":"demo","client_version":"0.1.0","remote_addr":"127.0.0.1:5000","connected_at_ms":1,"last_seen_ms":2,"pending_events":3}]"#.to_string(),
                                ),
                                (&Method::GET, "/api/events") => (
                                    StatusCode::OK,
                                    serde_json::to_string(&vec![sample_detail().summary]).unwrap(),
                                ),
                                (&Method::GET, "/api/events/evt-123") => (StatusCode::OK, detail_json),
                                (&Method::POST, "/api/events/evt-123/replay") => (
                                    StatusCode::OK,
                                    r#"{"event_id":"evt-123","subdomain":"demo","dispatched":true,"status":"dispatched"}"#.to_string(),
                                ),
                                (&Method::POST, "/api/subdomains/demo/replay-pending") => (
                                    StatusCode::OK,
                                    r#"{"subdomain":"demo","dispatched":3,"status":"dispatched"}"#.to_string(),
                                ),
                                _ => (StatusCode::NOT_FOUND, r#"{"error":"not_found"}"#.to_string()),
                            };
                            Ok::<_, hyper::Error>(
                                Response::builder()
                                    .status(status)
                                    .header("content-type", "application/json")
                                    .body(Full::new(Bytes::from(body)))
                                    .unwrap(),
                            )
                        }
                    });
                    let _ = http1::Builder::new().serve_connection(io, svc).await;
                });
            }
        });

        format!("http://{addr}")
    }

    fn test_server(admin_url: String, read_only: bool, redact_headers: bool) -> McpServer {
        McpServer::new(McpConfig {
            admin: AdminBaseConfig {
                admin_url,
                admin_token: None,
            },
            subdomain: Some("demo".into()),
            read_only,
            redact_headers,
            max_body_chars: 16_384,
        })
    }

    #[test]
    fn sensitive_header_detection_and_redaction() {
        assert!(is_sensitive_header("Authorization"));
        assert!(is_sensitive_header("stripe-signature"));
        assert!(is_sensitive_header("X-Hub-Signature-256"));
        assert!(is_sensitive_header("X-API-Key"));
        assert!(is_sensitive_header("Cookie"));
        assert!(is_sensitive_header("x-custom-secret"));
        assert!(!is_sensitive_header("content-type"));
        assert!(!is_sensitive_header("user-agent"));
        assert!(!is_sensitive_header("x-request-id"));
        assert!(!is_sensitive_header("x-pierlink-event-id"));

        let redacted = redact_headers(&sample_detail().headers);
        let auth = redacted.iter().find(|(k, _)| k == "authorization").unwrap();
        let req_id = redacted.iter().find(|(k, _)| k == "x-request-id").unwrap();
        assert_eq!(auth.1, "[REDACTED]");
        assert_eq!(req_id.1, "req-42");
    }

    #[test]
    fn build_curl_redacts_and_quotes_safely() {
        let mut detail = sample_detail();
        detail.body_utf8 = Some("{\"msg\":\"it's ok\"}".into());
        let cmd = build_curl_command(&detail, Some("http://127.0.0.1:3000"), true);
        assert!(cmd.contains("http://127.0.0.1:3000/webhooks/stripe?live=1"));
        assert!(cmd.contains("authorization: [REDACTED]"));
        assert!(cmd.contains("stripe-signature: [REDACTED]"));
        assert!(!cmd.contains("super-secret"));
        assert!(!cmd.contains("deadbeef"));
        assert!(cmd.contains("it'\\''s ok"));

        let unredacted = build_curl_command(&detail, Some("http://127.0.0.1:3000"), false);
        assert!(unredacted.contains("super-secret"));
    }

    #[tokio::test]
    async fn mcp_protocol_and_tools_end_to_end() {
        let admin_url = spawn_mock_admin().await;
        let server = test_server(admin_url.clone(), false, true);

        // Initialize echoes supported version
        let init = server
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{}}}"#)
            .await
            .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "pierlink");

        // Notification produces no output
        assert!(server
            .handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .is_none());

        // Invalid JSON -> -32700
        let bad = server.handle_line("{not json").await.unwrap();
        assert_eq!(bad["error"]["code"], -32700);

        // Unknown method -> -32601
        let unk = server
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"unknown/op"}"#)
            .await
            .unwrap();
        assert_eq!(unk["error"]["code"], -32601);

        // tools/list includes write tools when not read-only
        let tools = server
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#)
            .await
            .unwrap();
        let names: Vec<&str> = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"replay_event"));
        assert!(names.contains(&"replay_pending"));

        // get_event redacts sensitive headers by default
        let ev = server
            .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_event","arguments":{"event_id":"evt-123"}}}"#)
            .await
            .unwrap();
        assert_eq!(ev["result"]["isError"], false);
        let text = ev["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("[REDACTED]"));
        assert!(!text.contains("super-secret"));
        assert!(!text.contains("ak_live_999"));
        assert!(text.contains("req-42"));

        // 404 returns isError: true
        let missing = server
            .handle_line(r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"get_event","arguments":{"event_id":"missing-1"}}}"#)
            .await
            .unwrap();
        assert_eq!(missing["result"]["isError"], true);

        // replay_event & replay_pending succeed
        let rep = server
            .handle_line(r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"replay_event","arguments":{"event_id":"evt-123"}}}"#)
            .await
            .unwrap();
        assert_eq!(rep["result"]["isError"], false);
        assert!(rep["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("\"dispatched\": true"));

        let rep_all = server
            .handle_line(r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"replay_pending","arguments":{"include_failed":true}}}"#)
            .await
            .unwrap();
        assert_eq!(rep_all["result"]["isError"], false);

        // resources/read returns redacted event JSON
        let res = server
            .handle_line(r#"{"jsonrpc":"2.0","id":8,"method":"resources/read","params":{"uri":"pierlink://events/evt-123"}}"#)
            .await
            .unwrap();
        let res_text = res["result"]["contents"][0]["text"].as_str().unwrap();
        assert!(res_text.contains("[REDACTED]"));
        assert!(!res_text.contains("deadbeef"));

        // Path traversal rejected
        let trav = server
            .handle_line(r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"get_event","arguments":{"event_id":"../sessions"}}}"#)
            .await
            .unwrap();
        assert_eq!(trav["result"]["isError"], true);

        // read-only server hides and rejects write tools
        let ro = test_server(admin_url, true, true);
        let ro_tools = ro
            .handle_line(r#"{"jsonrpc":"2.0","id":10,"method":"tools/list"}"#)
            .await
            .unwrap();
        let ro_names: Vec<&str> = ro_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert!(!ro_names.contains(&"replay_event"));
        assert!(!ro_names.contains(&"replay_pending"));

        let ro_call = ro
            .handle_line(r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"replay_event","arguments":{"event_id":"evt-123"}}}"#)
            .await
            .unwrap();
        assert_eq!(ro_call["result"]["isError"], true);
    }
}
