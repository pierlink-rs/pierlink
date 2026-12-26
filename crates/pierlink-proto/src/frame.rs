use crate::types::HeaderPair;
use serde::{Deserialize, Serialize};

/// Frames sent from `pierlink-cli` to `pierlink-edge`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    /// Initial handshake registering/taking over a subdomain tunnel.
    Hello {
        protocol_version: u32,
        subdomain: String,
        token: String,
        client_version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resume_from_seq: Option<u64>,
    },
    /// Periodic keepalive ping.
    Ping { ts_ms: u64 },
    /// Acknowledgement sent after forwarding a webhook to the local target.
    WebhookAck {
        event_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status_code: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        latency_ms: u64,
        /// Captured local HTTP response headers (sent for live requests to enable passthrough).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resp_headers: Option<Vec<HeaderPair>>,
        /// Base64-encoded local HTTP response body (sent for live requests to enable passthrough).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resp_body_b64: Option<String>,
    },
}

/// Frames sent from `pierlink-edge` to `pierlink-cli`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    /// Handshake accepted.
    Welcome {
        session_id: String,
        subdomain: String,
        public_url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaced_session_id: Option<String>,
        heartbeat_interval_secs: u64,
        pending_count: u64,
    },
    /// Keepalive response.
    Pong { ts_ms: u64 },
    /// Durable webhook delivery (live or replayed from edge SQLite cache).
    WebhookDeliver {
        event_id: String,
        seq: u64,
        method: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        headers: Vec<HeaderPair>,
        body_b64: String,
        received_at_ms: i64,
        replay: bool,
        attempt: u32,
    },
    /// Sent to a previous/zombie session when a new connection takes over the subdomain.
    Kicked {
        reason: String,
        new_session_id: String,
    },
    /// Fatal protocol or authentication error before closing the connection.
    Error { code: String, message: String },
}
