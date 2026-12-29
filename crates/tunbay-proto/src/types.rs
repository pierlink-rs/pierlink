use serde::{Deserialize, Serialize};
use std::fmt;

/// Protocol version identifier exchanged during handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default maximum accepted webhook payload size (512 KiB).
pub const DEFAULT_MAX_BODY_BYTES: usize = 512 * 1024;

/// Maximum serialized wire frame size (2 MiB, covers base64 expansion + headers).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Default client-to-edge heartbeat interval in seconds.
pub const DEFAULT_HEARTBEAT_INTERVAL_SECS: u64 = 5;

/// Default edge session idle timeout in seconds before eviction.
pub const DEFAULT_HEARTBEAT_TIMEOUT_SECS: u64 = 15;

/// Default webhook retention window on edge storage (24 hours).
pub const DEFAULT_RETENTION_SECS: i64 = 24 * 60 * 60;

/// Single HTTP header pair preserving order and multi-value headers.
pub type HeaderPair = (String, String);

/// Delivery lifecycle state of a persisted webhook event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventStatus {
    Pending,
    Delivered,
    Failed,
}

impl EventStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivered => "delivered",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "delivered" => Self::Delivered,
            "failed" => Self::Failed,
            _ => Self::Pending,
        }
    }
}

impl fmt::Display for EventStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns `true` for HTTP hop-by-hop headers (plus `content-length`/`host`) that should not
/// be blindly copied when proxying requests or responses.
pub fn is_hop_by_hop_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
            | "content-length"
            | "host"
    )
}

/// Validates a subdomain label: 1..=63 chars, lowercase ASCII alphanumeric or hyphen,
/// cannot start or end with a hyphen. Reserved control labels are rejected.
pub fn validate_subdomain(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > 63 {
        return Err("subdomain length must be between 1 and 63 characters".into());
    }
    if s.starts_with('-') || s.ends_with('-') {
        return Err("subdomain cannot start or end with '-'".into());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("subdomain may only contain a-z, 0-9, and '-'".into());
    }
    if matches!(s.as_str(), "www" | "api" | "admin" | "relay" | "app") {
        return Err(format!("subdomain '{s}' is reserved"));
    }
    Ok(s)
}

/// Extracts `<subdomain>` from a `Host` header given a base domain (e.g. `localtest.me`).
/// Supports optional `:port` suffix.
pub fn extract_subdomain_from_host(host: &str, base_domain: &str) -> Option<String> {
    let host_no_port = host.split(':').next()?.trim().to_ascii_lowercase();
    let base = base_domain.trim().trim_start_matches('.').to_ascii_lowercase();
    let suffix = format!(".{base}");
    let prefix = host_no_port.strip_suffix(&suffix)?;
    if prefix.is_empty() || prefix.contains('.') {
        return None;
    }
    Some(prefix.to_string())
}

/// HTTP JSON response returned by edge ingress when a webhook is received.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngressResponse {
    pub event_id: String,
    pub subdomain: String,
    pub seq: u64,
    /// `"delivered"`, `"buffered"`, or `"failed"`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Summary DTO for `GET /api/events`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventSummaryDto {
    pub event_id: String,
    pub subdomain: String,
    pub seq: u64,
    pub method: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    pub body_size: usize,
    pub status: EventStatus,
    pub attempts: u32,
    pub received_at_ms: i64,
    pub expires_at_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub delivered_at_ms: Option<i64>,
}

/// Full event DTO for `GET /api/events/:id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventDetailDto {
    #[serde(flatten)]
    pub summary: EventSummaryDto,
    pub headers: Vec<HeaderPair>,
    pub body_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_utf8: Option<String>,
}

/// Active session summary DTO for `GET /api/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummaryDto {
    pub session_id: String,
    pub subdomain: String,
    pub client_version: String,
    pub remote_addr: String,
    pub connected_at_ms: i64,
    pub last_seen_ms: i64,
    pub pending_events: u64,
}

/// Response returned by `POST /api/events/:id/replay`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplayResponse {
    pub event_id: String,
    pub subdomain: String,
    pub dispatched: bool,
    pub status: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subdomain_validation_rules() {
        assert_eq!(validate_subdomain("Demo-1").unwrap(), "demo-1");
        assert!(validate_subdomain("").is_err());
        assert!(validate_subdomain("-bad").is_err());
        assert!(validate_subdomain("bad-").is_err());
        assert!(validate_subdomain("has.dot").is_err());
        assert!(validate_subdomain("admin").is_err());
    }

    #[test]
    fn extract_subdomain_handles_ports_and_case() {
        assert_eq!(
            extract_subdomain_from_host("Demo.LocalTest.me:8443", "localtest.me").as_deref(),
            Some("demo")
        );
        assert_eq!(
            extract_subdomain_from_host("stripe-dev.localtest.me", "localtest.me").as_deref(),
            Some("stripe-dev")
        );
        assert_eq!(
            extract_subdomain_from_host("localtest.me:8443", "localtest.me"),
            None
        );
        assert_eq!(
            extract_subdomain_from_host("a.b.localtest.me", "localtest.me"),
            None
        );
    }
}
