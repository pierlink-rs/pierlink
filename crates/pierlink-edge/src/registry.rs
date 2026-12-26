use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use pierlink_proto::{EventStatus, HeaderPair, ServerFrame, SessionSummaryDto};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot, watch};

use crate::store::{EventStore, StoredEvent};

#[derive(Debug, Clone)]
pub struct AckOutcome {
    pub status: EventStatus,
    pub status_code: Option<u16>,
    pub error: Option<String>,
    pub latency_ms: u64,
    pub resp_headers: Option<Vec<HeaderPair>>,
    pub resp_body_b64: Option<String>,
}

pub struct ActiveSession {
    pub session_id: String,
    pub subdomain: String,
    pub client_version: String,
    pub remote_addr: String,
    pub connected_at_ms: i64,
    pub last_seen_ms: AtomicI64,
    pub tx: mpsc::Sender<ServerFrame>,
    kick_tx: watch::Sender<Option<String>>,
    ack_waiters: Mutex<HashMap<String, oneshot::Sender<AckOutcome>>>,
}

impl ActiveSession {
    pub fn new(
        session_id: String,
        subdomain: String,
        client_version: String,
        remote_addr: String,
        now_ms: i64,
        tx: mpsc::Sender<ServerFrame>,
    ) -> (Arc<Self>, watch::Receiver<Option<String>>) {
        let (kick_tx, kick_rx) = watch::channel(None);
        let session = Arc::new(Self {
            session_id,
            subdomain,
            client_version,
            remote_addr,
            connected_at_ms: now_ms,
            last_seen_ms: AtomicI64::new(now_ms),
            tx,
            kick_tx,
            ack_waiters: Mutex::new(HashMap::new()),
        });
        (session, kick_rx)
    }

    pub fn touch(&self, now_ms: i64) {
        self.last_seen_ms.store(now_ms, Ordering::Relaxed);
    }

    pub fn last_seen(&self) -> i64 {
        self.last_seen_ms.load(Ordering::Relaxed)
    }

    pub fn register_ack_waiter(&self, event_id: String) -> oneshot::Receiver<AckOutcome> {
        let (tx, rx) = oneshot::channel();
        self.ack_waiters.lock().unwrap().insert(event_id, tx);
        rx
    }

    pub fn remove_ack_waiter(&self, event_id: &str) {
        self.ack_waiters.lock().unwrap().remove(event_id);
    }

    pub fn has_ack_waiter(&self, event_id: &str) -> bool {
        self.ack_waiters.lock().unwrap().contains_key(event_id)
    }

    pub fn clear_ack_waiters(&self) {
        self.ack_waiters.lock().unwrap().clear();
    }

    pub fn resolve_ack(&self, event_id: &str, outcome: AckOutcome) {
        if let Some(tx) = self.ack_waiters.lock().unwrap().remove(event_id) {
            let _ = tx.send(outcome);
        }
    }

    pub fn kick(&self, new_session_id: &str) {
        self.clear_ack_waiters();
        let _ = self.tx.try_send(ServerFrame::Kicked {
            reason: "replaced by a newer connection with the same subdomain".into(),
            new_session_id: new_session_id.to_string(),
        });
        let _ = self.kick_tx.send(Some(format!("kicked_by:{new_session_id}")));
    }

    pub fn to_frame_from_event(ev: &StoredEvent, replay: bool, attempt: u32) -> ServerFrame {
        ServerFrame::WebhookDeliver {
            event_id: ev.event_id.clone(),
            seq: ev.seq,
            method: ev.method.clone(),
            path: ev.path.clone(),
            query: ev.query.clone(),
            headers: ev.headers.clone(),
            body_b64: BASE64.encode(&ev.body),
            received_at_ms: ev.received_at_ms,
            replay,
            attempt,
        }
    }
}

#[derive(Clone, Default)]
pub struct SessionRegistry {
    sessions: Arc<Mutex<HashMap<String, Arc<ActiveSession>>>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a session, atomically replacing any existing (possibly zombie) session for the
    /// same subdomain and returning it so the caller can emit `Kicked`.
    pub fn register(&self, session: Arc<ActiveSession>) -> Option<Arc<ActiveSession>> {
        let mut map = self.sessions.lock().unwrap();
        let prev = map.insert(session.subdomain.clone(), session);
        if let Some(ref old) = prev {
            old.kick(&map.get(&old.subdomain).map(|s| s.session_id.as_str()).unwrap_or("new"));
        }
        prev
    }

    /// Removes the session only if it is still the active session for its subdomain.
    /// Prevents a dying/kicked session from deleting its replacement.
    pub fn unregister_if_same(&self, subdomain: &str, session_id: &str) {
        let mut map = self.sessions.lock().unwrap();
        if map
            .get(subdomain)
            .map(|s| s.session_id == session_id)
            .unwrap_or(false)
        {
            map.remove(subdomain);
        }
    }

    pub fn get(&self, subdomain: &str) -> Option<Arc<ActiveSession>> {
        self.sessions.lock().unwrap().get(subdomain).cloned()
    }

    pub fn list(&self, store: &EventStore, now_ms: i64) -> Vec<SessionSummaryDto> {
        let sessions: Vec<Arc<ActiveSession>> =
            self.sessions.lock().unwrap().values().cloned().collect();
        sessions
            .into_iter()
            .map(|s| {
                let pending_events = store.count_pending(&s.subdomain, now_ms).unwrap_or(0);
                SessionSummaryDto {
                    session_id: s.session_id.clone(),
                    subdomain: s.subdomain.clone(),
                    client_version: s.client_version.clone(),
                    remote_addr: s.remote_addr.clone(),
                    connected_at_ms: s.connected_at_ms,
                    last_seen_ms: s.last_seen(),
                    pending_events,
                }
            })
            .collect()
    }
}
