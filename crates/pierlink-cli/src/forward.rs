use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use bytes::Bytes;
use http::{HeaderName, HeaderValue, Method, Request, Uri};
use http_body_util::{BodyExt, Full};
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use pierlink_proto::{is_hop_by_hop_header, HeaderPair, DEFAULT_MAX_BODY_BYTES};
use std::time::{Duration, Instant};
use tokio::time::timeout;

pub type HttpClient = Client<HttpConnector, Full<Bytes>>;

pub fn new_http_client() -> HttpClient {
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    Client::builder(TokioExecutor::new()).build(connector)
}

pub struct ForwardOutcome {
    pub status_code: Option<u16>,
    pub error: Option<String>,
    pub latency_ms: u64,
    pub resp_headers: Option<Vec<HeaderPair>>,
    pub resp_body_b64: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub async fn forward_webhook(
    client: &HttpClient,
    target_base: &str,
    event_id: &str,
    seq: u64,
    method: &str,
    path: &str,
    query: Option<&str>,
    headers: &[HeaderPair],
    body_b64: &str,
    replay: bool,
    attempt: u32,
    forward_timeout: Duration,
) -> ForwardOutcome {
    let started = Instant::now();
    let body_bytes = match BASE64.decode(body_b64) {
        Ok(b) => b,
        Err(e) => {
            return ForwardOutcome {
                status_code: None,
                error: Some(format!("invalid base64 payload: {e}")),
                latency_ms: started.elapsed().as_millis() as u64,
                resp_headers: None,
                resp_body_b64: None,
            };
        }
    };

    let base = target_base.trim_end_matches('/');
    let rel_path = if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    };
    let full_url = match query.filter(|q| !q.is_empty()) {
        Some(q) => format!("{base}{rel_path}?{q}"),
        None => format!("{base}{rel_path}"),
    };

    let uri: Uri = match full_url.parse() {
        Ok(u) => u,
        Err(e) => {
            return ForwardOutcome {
                status_code: None,
                error: Some(format!("invalid target uri '{full_url}': {e}")),
                latency_ms: started.elapsed().as_millis() as u64,
                resp_headers: None,
                resp_body_b64: None,
            };
        }
    };

    let http_method = match Method::from_bytes(method.as_bytes()) {
        Ok(m) => m,
        Err(e) => {
            return ForwardOutcome {
                status_code: None,
                error: Some(format!("invalid method '{method}': {e}")),
                latency_ms: started.elapsed().as_millis() as u64,
                resp_headers: None,
                resp_body_b64: None,
            };
        }
    };

    let mut builder = Request::builder().method(http_method).uri(uri);
    for (k, v) in headers {
        if is_hop_by_hop_header(k) {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            builder = builder.header(name, val);
        }
    }

    builder = builder
        .header("x-pierlink-event-id", event_id)
        .header("x-pierlink-seq", seq.to_string())
        .header("x-pierlink-replay", if replay { "true" } else { "false" })
        .header("x-pierlink-attempt", attempt.to_string());

    let req = match builder.body(Full::new(Bytes::from(body_bytes))) {
        Ok(r) => r,
        Err(e) => {
            return ForwardOutcome {
                status_code: None,
                error: Some(format!("failed building local request: {e}")),
                latency_ms: started.elapsed().as_millis() as u64,
                resp_headers: None,
                resp_body_b64: None,
            };
        }
    };

    match timeout(forward_timeout, client.request(req)).await {
        Ok(Ok(resp)) => {
            let status = resp.status().as_u16();
            if replay {
                // Replays are fire-and-forget from the edge HTTP perspective; drain to reuse conn.
                let _ = resp.into_body().collect().await;
                return ForwardOutcome {
                    status_code: Some(status),
                    error: None,
                    latency_ms: started.elapsed().as_millis() as u64,
                    resp_headers: None,
                    resp_body_b64: None,
                };
            }

            let resp_headers: Vec<HeaderPair> = resp
                .headers()
                .iter()
                .filter_map(|(k, v)| {
                    let name = k.as_str();
                    if is_hop_by_hop_header(name)
                        || name.to_ascii_lowercase().starts_with("x-pierlink-")
                    {
                        return None;
                    }
                    let val = v.to_str().ok()?;
                    Some((name.to_string(), val.to_string()))
                })
                .collect();

            let mut body_stream = resp.into_body();
            let mut body_buf = Vec::new();
            let mut body_err: Option<String> = None;
            while let Some(frame_res) = body_stream.frame().await {
                match frame_res {
                    Ok(frame) => {
                        if let Ok(chunk) = frame.into_data() {
                            if body_buf.len() + chunk.len() > DEFAULT_MAX_BODY_BYTES {
                                body_err = Some(format!(
                                    "local response body exceeded {DEFAULT_MAX_BODY_BYTES} bytes"
                                ));
                                break;
                            }
                            body_buf.extend_from_slice(&chunk);
                        }
                    }
                    Err(e) => {
                        body_err = Some(format!("failed reading local response body: {e}"));
                        break;
                    }
                }
            }

            if let Some(err) = body_err {
                ForwardOutcome {
                    status_code: Some(status),
                    error: Some(err),
                    latency_ms: started.elapsed().as_millis() as u64,
                    resp_headers: None,
                    resp_body_b64: None,
                }
            } else {
                ForwardOutcome {
                    status_code: Some(status),
                    error: None,
                    latency_ms: started.elapsed().as_millis() as u64,
                    resp_headers: Some(resp_headers),
                    resp_body_b64: if body_buf.is_empty() {
                        None
                    } else {
                        Some(BASE64.encode(&body_buf))
                    },
                }
            }
        }
        Ok(Err(e)) => ForwardOutcome {
            status_code: None,
            error: Some(format!("local forward error: {e}")),
            latency_ms: started.elapsed().as_millis() as u64,
            resp_headers: None,
            resp_body_b64: None,
        },
        Err(_) => ForwardOutcome {
            status_code: None,
            error: Some(format!(
                "local forward timed out after {}ms",
                forward_timeout.as_millis()
            )),
            latency_ms: started.elapsed().as_millis() as u64,
            resp_headers: None,
            resp_body_b64: None,
        },
    }
}

pub async fn admin_request(
    client: &HttpClient,
    method: Method,
    url: &str,
    admin_token: Option<&str>,
) -> Result<(u16, String)> {
    let uri: Uri = url.parse().with_context(|| format!("invalid url '{url}'"))?;
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(tok) = admin_token {
        builder = builder.header("authorization", format!("Bearer {tok}"));
    }
    let req = builder.body(Full::new(Bytes::new()))?;
    let resp = client
        .request(req)
        .await
        .with_context(|| format!("request failed for {url}"))?;
    let status = resp.status().as_u16();
    let collected = resp.into_body().collect().await?.to_bytes();
    let text = String::from_utf8_lossy(&collected).into_owned();
    if status >= 400 {
        bail!("admin API returned HTTP {status}: {text}");
    }
    Ok((status, text))
}
