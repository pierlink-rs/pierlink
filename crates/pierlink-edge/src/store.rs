use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use pierlink_proto::{EventDetailDto, EventStatus, EventSummaryDto, HeaderPair};
use sha2::{Digest, Sha256};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::path::Path;
use std::ptr;
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;

#[link(name = "sqlite3")]
extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        pp_db: *mut *mut sqlite3,
        flags: c_int,
        z_vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close_v2(db: *mut sqlite3) -> c_int;
    fn sqlite3_busy_timeout(db: *mut sqlite3, ms: c_int) -> c_int;
    fn sqlite3_exec(
        db: *mut sqlite3,
        sql: *const c_char,
        callback: Option<extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>,
        arg: *mut c_void,
        errmsg: *mut *mut c_char,
    ) -> c_int;
    fn sqlite3_free(ptr: *mut c_void);
    fn sqlite3_errmsg(db: *mut sqlite3) -> *const c_char;
    fn sqlite3_changes(db: *mut sqlite3) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut sqlite3,
        z_sql: *const c_char,
        n_byte: c_int,
        pp_stmt: *mut *mut sqlite3_stmt,
        pz_tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_finalize(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_step(stmt: *mut sqlite3_stmt) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut sqlite3_stmt,
        idx: c_int,
        val: *const c_char,
        n: c_int,
        destructor: Option<extern "C" fn(*mut c_void)>,
    ) -> c_int;
    fn sqlite3_bind_blob(
        stmt: *mut sqlite3_stmt,
        idx: c_int,
        val: *const c_void,
        n: c_int,
        destructor: Option<extern "C" fn(*mut c_void)>,
    ) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut sqlite3_stmt, idx: c_int, val: i64) -> c_int;
    fn sqlite3_bind_null(stmt: *mut sqlite3_stmt, idx: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut sqlite3_stmt, col: c_int) -> i64;
    fn sqlite3_column_type(stmt: *mut sqlite3_stmt, col: c_int) -> c_int;
    fn sqlite3_column_text(stmt: *mut sqlite3_stmt, col: c_int) -> *const u8;
    fn sqlite3_column_blob(stmt: *mut sqlite3_stmt, col: c_int) -> *const c_void;
    fn sqlite3_column_bytes(stmt: *mut sqlite3_stmt, col: c_int) -> c_int;
}

#[repr(C)]
struct sqlite3 {
    _private: [u8; 0],
}

#[repr(C)]
struct sqlite3_stmt {
    _private: [u8; 0],
}

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_NULL: c_int = 5;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;

fn sqlite_transient() -> Option<extern "C" fn(*mut c_void)> {
    // SQLITE_TRANSIENT is ((sqlite3_destructor_type)-1)
    let ptr = usize::MAX as *const ();
    unsafe { std::mem::transmute::<*const (), Option<extern "C" fn(*mut c_void)>>(ptr) }
}

struct SqliteConn(*mut sqlite3);

unsafe impl Send for SqliteConn {}

impl Drop for SqliteConn {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                sqlite3_close_v2(self.0);
            }
        }
    }
}

struct Stmt(*mut sqlite3_stmt);

impl Drop for Stmt {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                sqlite3_finalize(self.0);
            }
        }
    }
}

impl SqliteConn {
    fn last_error(&self) -> String {
        unsafe {
            let p = sqlite3_errmsg(self.0);
            if p.is_null() {
                "unknown sqlite error".into()
            } else {
                CStr::from_ptr(p).to_string_lossy().into_owned()
            }
        }
    }

    fn exec(&self, sql: &str) -> Result<()> {
        let c_sql = CString::new(sql)?;
        let mut errmsg: *mut c_char = ptr::null_mut();
        let rc = unsafe { sqlite3_exec(self.0, c_sql.as_ptr(), None, ptr::null_mut(), &mut errmsg) };
        if rc != SQLITE_OK {
            let msg = if !errmsg.is_null() {
                let s = unsafe { CStr::from_ptr(errmsg).to_string_lossy().into_owned() };
                unsafe { sqlite3_free(errmsg as *mut c_void) };
                s
            } else {
                self.last_error()
            };
            bail!("sqlite exec failed (rc={rc}): {msg}");
        }
        Ok(())
    }

    fn prepare(&self, sql: &str) -> Result<Stmt> {
        let mut stmt: *mut sqlite3_stmt = ptr::null_mut();
        let rc = unsafe {
            sqlite3_prepare_v2(
                self.0,
                sql.as_ptr() as *const c_char,
                sql.len() as c_int,
                &mut stmt,
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK || stmt.is_null() {
            bail!("sqlite prepare failed (rc={rc}): {} | sql={sql}", self.last_error());
        }
        Ok(Stmt(stmt))
    }

    fn changes(&self) -> usize {
        unsafe { sqlite3_changes(self.0).max(0) as usize }
    }
}

impl Stmt {
    fn bind_text(&self, idx: c_int, val: &str) -> Result<()> {
        let rc = unsafe {
            sqlite3_bind_text(
                self.0,
                idx,
                val.as_ptr() as *const c_char,
                val.len() as c_int,
                sqlite_transient(),
            )
        };
        if rc != SQLITE_OK {
            bail!("sqlite bind_text failed (idx={idx}, rc={rc})");
        }
        Ok(())
    }

    fn bind_opt_text(&self, idx: c_int, val: Option<&str>) -> Result<()> {
        match val {
            Some(s) => self.bind_text(idx, s),
            None => self.bind_null(idx),
        }
    }

    fn bind_blob(&self, idx: c_int, val: &[u8]) -> Result<()> {
        let rc = unsafe {
            sqlite3_bind_blob(
                self.0,
                idx,
                if val.is_empty() {
                    b"".as_ptr() as *const c_void
                } else {
                    val.as_ptr() as *const c_void
                },
                val.len() as c_int,
                sqlite_transient(),
            )
        };
        if rc != SQLITE_OK {
            bail!("sqlite bind_blob failed (idx={idx}, rc={rc})");
        }
        Ok(())
    }

    fn bind_int64(&self, idx: c_int, val: i64) -> Result<()> {
        let rc = unsafe { sqlite3_bind_int64(self.0, idx, val) };
        if rc != SQLITE_OK {
            bail!("sqlite bind_int64 failed (idx={idx}, rc={rc})");
        }
        Ok(())
    }

    fn bind_null(&self, idx: c_int) -> Result<()> {
        let rc = unsafe { sqlite3_bind_null(self.0, idx) };
        if rc != SQLITE_OK {
            bail!("sqlite bind_null failed (idx={idx}, rc={rc})");
        }
        Ok(())
    }

    fn step(&self) -> c_int {
        unsafe { sqlite3_step(self.0) }
    }

    fn col_i64(&self, col: c_int) -> i64 {
        unsafe { sqlite3_column_int64(self.0, col) }
    }

    fn col_opt_i64(&self, col: c_int) -> Option<i64> {
        if unsafe { sqlite3_column_type(self.0, col) } == SQLITE_NULL {
            None
        } else {
            Some(self.col_i64(col))
        }
    }

    fn col_text(&self, col: c_int) -> String {
        unsafe {
            let p = sqlite3_column_text(self.0, col);
            let len = sqlite3_column_bytes(self.0, col);
            if p.is_null() || len <= 0 {
                return String::new();
            }
            let slice = std::slice::from_raw_parts(p, len as usize);
            String::from_utf8_lossy(slice).into_owned()
        }
    }

    fn col_opt_text(&self, col: c_int) -> Option<String> {
        if unsafe { sqlite3_column_type(self.0, col) } == SQLITE_NULL {
            None
        } else {
            Some(self.col_text(col))
        }
    }

    fn col_blob(&self, col: c_int) -> Vec<u8> {
        unsafe {
            let p = sqlite3_column_blob(self.0, col) as *const u8;
            let len = sqlite3_column_bytes(self.0, col);
            if p.is_null() || len <= 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(p, len as usize).to_vec()
        }
    }
}

#[derive(Debug, Clone)]
pub struct StoredEvent {
    pub event_id: String,
    pub subdomain: String,
    pub seq: u64,
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<HeaderPair>,
    pub body: Vec<u8>,
    pub received_at_ms: i64,
    pub expires_at_ms: i64,
    pub status: EventStatus,
    pub attempts: u32,
    pub delivered_at_ms: Option<i64>,
    pub last_status_code: Option<u16>,
    pub last_error: Option<String>,
    pub last_latency_ms: Option<u64>,
}

impl StoredEvent {
    pub fn to_summary(&self) -> EventSummaryDto {
        EventSummaryDto {
            event_id: self.event_id.clone(),
            subdomain: self.subdomain.clone(),
            seq: self.seq,
            method: self.method.clone(),
            path: self.path.clone(),
            query: self.query.clone(),
            body_size: self.body.len(),
            status: self.status,
            attempts: self.attempts,
            received_at_ms: self.received_at_ms,
            expires_at_ms: self.expires_at_ms,
            last_status_code: self.last_status_code,
            last_error: self.last_error.clone(),
            last_latency_ms: self.last_latency_ms,
            delivered_at_ms: self.delivered_at_ms,
        }
    }

    pub fn to_detail(&self) -> EventDetailDto {
        EventDetailDto {
            summary: self.to_summary(),
            headers: self.headers.clone(),
            body_b64: BASE64.encode(&self.body),
            body_utf8: std::str::from_utf8(&self.body).ok().map(ToOwned::to_owned),
        }
    }
}

pub struct NewEvent<'a> {
    pub event_id: &'a str,
    pub subdomain: &'a str,
    pub method: &'a str,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub headers: &'a [HeaderPair],
    pub body: &'a [u8],
    pub received_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(Clone)]
pub struct EventStore {
    conn: Arc<Mutex<SqliteConn>>,
}

impl EventStore {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("failed to create db dir {}", parent.display()))?;
            }
        }
        let path_str = path
            .to_str()
            .context("database path must be valid UTF-8")?;
        Self::open_str(path_str)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::open_str(":memory:")
    }

    fn open_str(path_str: &str) -> Result<Self> {
        let c_path = CString::new(path_str)?;
        let mut db: *mut sqlite3 = ptr::null_mut();
        let rc = unsafe {
            sqlite3_open_v2(
                c_path.as_ptr(),
                &mut db,
                SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX,
                ptr::null(),
            )
        };
        let conn = SqliteConn(db);
        if rc != SQLITE_OK {
            bail!("failed to open sqlite db '{path_str}': {}", conn.last_error());
        }
        unsafe {
            sqlite3_busy_timeout(conn.0, 5_000);
        }

        conn.exec(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;

             CREATE TABLE IF NOT EXISTS subdomains (
                 subdomain TEXT PRIMARY KEY,
                 token_hash TEXT NOT NULL,
                 next_seq INTEGER NOT NULL DEFAULT 1,
                 last_session_id TEXT,
                 created_at_ms INTEGER NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS webhook_events (
                 event_id TEXT PRIMARY KEY,
                 subdomain TEXT NOT NULL,
                 seq INTEGER NOT NULL,
                 method TEXT NOT NULL,
                 path TEXT NOT NULL,
                 query TEXT,
                 headers_json TEXT NOT NULL,
                 body BLOB NOT NULL,
                 body_size INTEGER NOT NULL,
                 received_at_ms INTEGER NOT NULL,
                 expires_at_ms INTEGER NOT NULL,
                 status TEXT NOT NULL,
                 attempts INTEGER NOT NULL DEFAULT 0,
                 last_attempt_at_ms INTEGER,
                 delivered_at_ms INTEGER,
                 last_status_code INTEGER,
                 last_error TEXT,
                 last_latency_ms INTEGER,
                 UNIQUE(subdomain, seq)
             );

             CREATE INDEX IF NOT EXISTS idx_events_sub_status_seq
                 ON webhook_events(subdomain, status, seq);
             CREATE INDEX IF NOT EXISTS idx_events_expires
                 ON webhook_events(expires_at_ms);

             CREATE TABLE IF NOT EXISTS sessions (
                 session_id TEXT PRIMARY KEY,
                 subdomain TEXT NOT NULL,
                 client_version TEXT NOT NULL,
                 remote_addr TEXT NOT NULL,
                 connected_at_ms INTEGER NOT NULL,
                 disconnected_at_ms INTEGER,
                 disconnect_reason TEXT
             );",
        )?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SqliteConn> {
        self.conn.lock().expect("sqlite mutex poisoned")
    }

    /// Registers a subdomain on first connect or verifies its token hash on reconnect.
    /// Returns `Ok(true)` if newly registered, `Ok(false)` if existing owner verified.
    pub fn verify_or_register_subdomain(
        &self,
        subdomain: &str,
        token: &str,
        session_id: &str,
        now_ms: i64,
    ) -> Result<bool> {
        let token_hash = hash_token(token);
        let conn = self.lock();
        conn.exec("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<bool> {
            let existing: Option<String> = {
                let stmt = conn.prepare("SELECT token_hash FROM subdomains WHERE subdomain = ?1")?;
                stmt.bind_text(1, subdomain)?;
                if stmt.step() == SQLITE_ROW {
                    Some(stmt.col_text(0))
                } else {
                    None
                }
            };

            match existing {
                Some(stored_hash) => {
                    let eq = stored_hash.as_bytes().ct_eq(token_hash.as_bytes()).unwrap_u8() == 1;
                    if !eq {
                        bail!("token mismatch for subdomain '{subdomain}'");
                    }
                    let stmt = conn.prepare(
                        "UPDATE subdomains SET last_session_id = ?1, updated_at_ms = ?2 WHERE subdomain = ?3",
                    )?;
                    stmt.bind_text(1, session_id)?;
                    stmt.bind_int64(2, now_ms)?;
                    stmt.bind_text(3, subdomain)?;
                    let rc = stmt.step();
                    if rc != SQLITE_DONE {
                        bail!("update subdomain failed: {}", conn.last_error());
                    }
                    Ok(false)
                }
                None => {
                    let max_seq: i64 = {
                        let q = conn.prepare(
                            "SELECT COALESCE(MAX(seq), 0) + 1 FROM webhook_events WHERE subdomain = ?1",
                        )?;
                        q.bind_text(1, subdomain)?;
                        if q.step() == SQLITE_ROW {
                            q.col_i64(0)
                        } else {
                            1
                        }
                    };
                    let stmt = conn.prepare(
                        "INSERT INTO subdomains (subdomain, token_hash, next_seq, last_session_id, created_at_ms, updated_at_ms)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                    )?;
                    stmt.bind_text(1, subdomain)?;
                    stmt.bind_text(2, &token_hash)?;
                    stmt.bind_int64(3, max_seq)?;
                    stmt.bind_text(4, session_id)?;
                    stmt.bind_int64(5, now_ms)?;
                    let rc = stmt.step();
                    if rc != SQLITE_DONE {
                        bail!("insert subdomain failed: {}", conn.last_error());
                    }
                    Ok(true)
                }
            }
        })();

        match res {
            Ok(v) => {
                conn.exec("COMMIT")?;
                Ok(v)
            }
            Err(e) => {
                let _ = conn.exec("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn record_session_open(
        &self,
        session_id: &str,
        subdomain: &str,
        client_version: &str,
        remote_addr: &str,
        now_ms: i64,
    ) -> Result<()> {
        let conn = self.lock();
        let stmt = conn.prepare(
            "INSERT INTO sessions (session_id, subdomain, client_version, remote_addr, connected_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        stmt.bind_text(1, session_id)?;
        stmt.bind_text(2, subdomain)?;
        stmt.bind_text(3, client_version)?;
        stmt.bind_text(4, remote_addr)?;
        stmt.bind_int64(5, now_ms)?;
        if stmt.step() != SQLITE_DONE {
            bail!("insert session failed: {}", conn.last_error());
        }
        Ok(())
    }

    pub fn record_session_close(&self, session_id: &str, reason: &str, now_ms: i64) -> Result<()> {
        let conn = self.lock();
        let stmt = conn.prepare(
            "UPDATE sessions SET disconnected_at_ms = ?1, disconnect_reason = ?2 WHERE session_id = ?3",
        )?;
        stmt.bind_int64(1, now_ms)?;
        stmt.bind_text(2, reason)?;
        stmt.bind_text(3, session_id)?;
        if stmt.step() != SQLITE_DONE {
            bail!("close session failed: {}", conn.last_error());
        }
        Ok(())
    }

    /// Persists an incoming webhook event with a per-subdomain monotonic sequence number.
    /// Always persists before forwarding to achieve at-least-once delivery.
    pub fn insert_event(&self, ev: NewEvent<'_>) -> Result<StoredEvent> {
        let headers_json = serde_json::to_string(ev.headers)?;
        let conn = self.lock();
        conn.exec("BEGIN IMMEDIATE")?;
        let res = (|| -> Result<u64> {
            // Ensure subdomain row exists even if a webhook arrives before the CLI ever connects.
            let existing: Option<i64> = {
                let stmt = conn.prepare("SELECT next_seq FROM subdomains WHERE subdomain = ?1")?;
                stmt.bind_text(1, ev.subdomain)?;
                if stmt.step() == SQLITE_ROW {
                    Some(stmt.col_i64(0))
                } else {
                    None
                }
            };

            let seq: i64 = match existing {
                Some(next) => {
                    let stmt = conn.prepare(
                        "UPDATE subdomains SET next_seq = ?1, updated_at_ms = ?2 WHERE subdomain = ?3",
                    )?;
                    stmt.bind_int64(1, next + 1)?;
                    stmt.bind_int64(2, ev.received_at_ms)?;
                    stmt.bind_text(3, ev.subdomain)?;
                    if stmt.step() != SQLITE_DONE {
                        bail!("update next_seq failed: {}", conn.last_error());
                    }
                    next
                }
                None => {
                    // Use empty token_hash placeholder so first CLI connect can claim it via empty?
                    // Better: keep seq tracking separate? No, let's check next_seq from max(seq) if
                    // a webhook arrived before first CLI registration!
                    let stmt = conn.prepare(
                        "SELECT COALESCE(MAX(seq), 0) + 1 FROM webhook_events WHERE subdomain = ?1",
                    )?;
                    stmt.bind_text(1, ev.subdomain)?;
                    if stmt.step() == SQLITE_ROW {
                        stmt.col_i64(0)
                    } else {
                        1
                    }
                }
            };

            let stmt = conn.prepare(
                "INSERT INTO webhook_events (
                    event_id, subdomain, seq, method, path, query, headers_json, body, body_size,
                    received_at_ms, expires_at_ms, status, attempts
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 0)",
            )?;
            stmt.bind_text(1, ev.event_id)?;
            stmt.bind_text(2, ev.subdomain)?;
            stmt.bind_int64(3, seq)?;
            stmt.bind_text(4, ev.method)?;
            stmt.bind_text(5, ev.path)?;
            stmt.bind_opt_text(6, ev.query)?;
            stmt.bind_text(7, &headers_json)?;
            stmt.bind_blob(8, ev.body)?;
            stmt.bind_int64(9, ev.body.len() as i64)?;
            stmt.bind_int64(10, ev.received_at_ms)?;
            stmt.bind_int64(11, ev.expires_at_ms)?;
            if stmt.step() != SQLITE_DONE {
                bail!("insert event failed: {}", conn.last_error());
            }
            Ok(seq as u64)
        })();

        match res {
            Ok(seq) => {
                conn.exec("COMMIT")?;
                Ok(StoredEvent {
                    event_id: ev.event_id.to_string(),
                    subdomain: ev.subdomain.to_string(),
                    seq,
                    method: ev.method.to_string(),
                    path: ev.path.to_string(),
                    query: ev.query.map(ToOwned::to_owned),
                    headers: ev.headers.to_vec(),
                    body: ev.body.to_vec(),
                    received_at_ms: ev.received_at_ms,
                    expires_at_ms: ev.expires_at_ms,
                    status: EventStatus::Pending,
                    attempts: 0,
                    delivered_at_ms: None,
                    last_status_code: None,
                    last_error: None,
                    last_latency_ms: None,
                })
            }
            Err(e) => {
                let _ = conn.exec("ROLLBACK");
                Err(e)
            }
        }
    }

    pub fn mark_attempt(&self, event_id: &str, now_ms: i64) -> Result<u32> {
        let conn = self.lock();
        let stmt = conn.prepare(
            "UPDATE webhook_events
             SET attempts = attempts + 1, last_attempt_at_ms = ?1
             WHERE event_id = ?2",
        )?;
        stmt.bind_int64(1, now_ms)?;
        stmt.bind_text(2, event_id)?;
        if stmt.step() != SQLITE_DONE {
            bail!("mark_attempt failed: {}", conn.last_error());
        }
        let q = conn.prepare("SELECT attempts FROM webhook_events WHERE event_id = ?1")?;
        q.bind_text(1, event_id)?;
        if q.step() == SQLITE_ROW {
            Ok(q.col_i64(0) as u32)
        } else {
            Ok(1)
        }
    }

    pub fn record_ack(
        &self,
        event_id: &str,
        status_code: Option<u16>,
        error: Option<&str>,
        latency_ms: u64,
        now_ms: i64,
    ) -> Result<EventStatus> {
        let new_status = match (status_code, error) {
            (Some(code), None) if code < 500 => EventStatus::Delivered,
            _ => EventStatus::Failed,
        };
        let delivered_at = if new_status == EventStatus::Delivered {
            Some(now_ms)
        } else {
            None
        };

        let conn = self.lock();
        let stmt = conn.prepare(
            "UPDATE webhook_events
             SET status = ?1,
                 last_status_code = ?2,
                 last_error = ?3,
                 last_latency_ms = ?4,
                 delivered_at_ms = COALESCE(?5, delivered_at_ms)
             WHERE event_id = ?6",
        )?;
        stmt.bind_text(1, new_status.as_str())?;
        match status_code {
            Some(c) => stmt.bind_int64(2, c as i64)?,
            None => stmt.bind_null(2)?,
        }
        stmt.bind_opt_text(3, error)?;
        stmt.bind_int64(4, latency_ms as i64)?;
        match delivered_at {
            Some(ts) => stmt.bind_int64(5, ts)?,
            None => stmt.bind_null(5)?,
        }
        stmt.bind_text(6, event_id)?;
        if stmt.step() != SQLITE_DONE {
            bail!("record_ack failed: {}", conn.last_error());
        }
        Ok(new_status)
    }

    pub fn count_pending(&self, subdomain: &str, now_ms: i64) -> Result<u64> {
        let conn = self.lock();
        let stmt = conn.prepare(
            "SELECT COUNT(*) FROM webhook_events
             WHERE subdomain = ?1 AND status = 'pending' AND expires_at_ms > ?2",
        )?;
        stmt.bind_text(1, subdomain)?;
        stmt.bind_int64(2, now_ms)?;
        if stmt.step() == SQLITE_ROW {
            Ok(stmt.col_i64(0).max(0) as u64)
        } else {
            Ok(0)
        }
    }

    pub fn list_pending_for_replay(
        &self,
        subdomain: &str,
        now_ms: i64,
        include_failed: bool,
        limit: usize,
    ) -> Result<Vec<StoredEvent>> {
        let conn = self.lock();
        let sql = if include_failed {
            "SELECT event_id, subdomain, seq, method, path, query, headers_json, body,
                    received_at_ms, expires_at_ms, status, attempts, delivered_at_ms,
                    last_status_code, last_error, last_latency_ms
             FROM webhook_events
             WHERE subdomain = ?1 AND status IN ('pending', 'failed') AND expires_at_ms > ?2
             ORDER BY seq ASC
             LIMIT ?3"
        } else {
            "SELECT event_id, subdomain, seq, method, path, query, headers_json, body,
                    received_at_ms, expires_at_ms, status, attempts, delivered_at_ms,
                    last_status_code, last_error, last_latency_ms
             FROM webhook_events
             WHERE subdomain = ?1 AND status = 'pending' AND expires_at_ms > ?2
             ORDER BY seq ASC
             LIMIT ?3"
        };
        let stmt = conn.prepare(sql)?;
        stmt.bind_text(1, subdomain)?;
        stmt.bind_int64(2, now_ms)?;
        stmt.bind_int64(3, limit as i64)?;
        let mut out = Vec::new();
        while stmt.step() == SQLITE_ROW {
            out.push(row_to_event(&stmt));
        }
        Ok(out)
    }

    pub fn get_event(&self, event_id: &str) -> Result<Option<StoredEvent>> {
        let conn = self.lock();
        let stmt = conn.prepare(
            "SELECT event_id, subdomain, seq, method, path, query, headers_json, body,
                    received_at_ms, expires_at_ms, status, attempts, delivered_at_ms,
                    last_status_code, last_error, last_latency_ms
             FROM webhook_events
             WHERE event_id = ?1",
        )?;
        stmt.bind_text(1, event_id)?;
        if stmt.step() == SQLITE_ROW {
            Ok(Some(row_to_event(&stmt)))
        } else {
            Ok(None)
        }
    }

    pub fn reset_event_to_pending(&self, event_id: &str) -> Result<Option<StoredEvent>> {
        {
            let conn = self.lock();
            let stmt = conn.prepare(
                "UPDATE webhook_events
                 SET status = 'pending', last_error = NULL
                 WHERE event_id = ?1",
            )?;
            stmt.bind_text(1, event_id)?;
            if stmt.step() != SQLITE_DONE {
                bail!("reset_event_to_pending failed: {}", conn.last_error());
            }
            if conn.changes() == 0 {
                return Ok(None);
            }
        }
        self.get_event(event_id)
    }

    pub fn list_events(
        &self,
        subdomain: Option<&str>,
        status: Option<&str>,
        limit: usize,
    ) -> Result<Vec<EventSummaryDto>> {
        let conn = self.lock();
        let mut sql = String::from(
            "SELECT event_id, subdomain, seq, method, path, query, body_size,
                    status, attempts, received_at_ms, expires_at_ms,
                    last_status_code, last_error, last_latency_ms, delivered_at_ms
             FROM webhook_events WHERE 1=1",
        );
        let mut binds: Vec<String> = Vec::new();
        if let Some(sub) = subdomain.filter(|s| !s.is_empty()) {
            binds.push(sub.to_string());
            sql.push_str(&format!(" AND subdomain = ?{}", binds.len()));
        }
        if let Some(st) = status.filter(|s| !s.is_empty() && *s != "all") {
            binds.push(st.to_string());
            sql.push_str(&format!(" AND status = ?{}", binds.len()));
        }
        binds.push(limit.clamp(1, 500).to_string());
        sql.push_str(&format!(" ORDER BY received_at_ms DESC, seq DESC LIMIT ?{}", binds.len()));

        let stmt = conn.prepare(&sql)?;
        for (i, val) in binds.iter().enumerate() {
            if i == binds.len() - 1 {
                stmt.bind_int64((i + 1) as c_int, val.parse::<i64>().unwrap_or(50))?;
            } else {
                stmt.bind_text((i + 1) as c_int, val)?;
            }
        }

        let mut out = Vec::new();
        while stmt.step() == SQLITE_ROW {
            out.push(EventSummaryDto {
                event_id: stmt.col_text(0),
                subdomain: stmt.col_text(1),
                seq: stmt.col_i64(2).max(0) as u64,
                method: stmt.col_text(3),
                path: stmt.col_text(4),
                query: stmt.col_opt_text(5),
                body_size: stmt.col_i64(6).max(0) as usize,
                status: EventStatus::parse(&stmt.col_text(7)),
                attempts: stmt.col_i64(8).max(0) as u32,
                received_at_ms: stmt.col_i64(9),
                expires_at_ms: stmt.col_i64(10),
                last_status_code: stmt.col_opt_i64(11).map(|v| v as u16),
                last_error: stmt.col_opt_text(12),
                last_latency_ms: stmt.col_opt_i64(13).map(|v| v.max(0) as u64),
                delivered_at_ms: stmt.col_opt_i64(14),
            });
        }
        Ok(out)
    }

    pub fn purge_expired(&self, now_ms: i64) -> Result<usize> {
        let conn = self.lock();
        let stmt = conn.prepare("DELETE FROM webhook_events WHERE expires_at_ms <= ?1")?;
        stmt.bind_int64(1, now_ms)?;
        if stmt.step() != SQLITE_DONE {
            bail!("purge_expired failed: {}", conn.last_error());
        }
        Ok(conn.changes())
    }
}

fn row_to_event(stmt: &Stmt) -> StoredEvent {
    let headers_json = stmt.col_text(6);
    let headers: Vec<HeaderPair> = serde_json::from_str(&headers_json).unwrap_or_default();
    StoredEvent {
        event_id: stmt.col_text(0),
        subdomain: stmt.col_text(1),
        seq: stmt.col_i64(2).max(0) as u64,
        method: stmt.col_text(3),
        path: stmt.col_text(4),
        query: stmt.col_opt_text(5),
        headers,
        body: stmt.col_blob(7),
        received_at_ms: stmt.col_i64(8),
        expires_at_ms: stmt.col_i64(9),
        status: EventStatus::parse(&stmt.col_text(10)),
        attempts: stmt.col_i64(11).max(0) as u32,
        delivered_at_ms: stmt.col_opt_i64(12),
        last_status_code: stmt.col_opt_i64(13).map(|v| v as u16),
        last_error: stmt.col_opt_text(14),
        last_latency_ms: stmt.col_opt_i64(15).map(|v| v.max(0) as u64),
    }
}

pub fn hash_token(token: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subdomain_auth_and_event_lifecycle() {
        let store = EventStore::open_in_memory().unwrap();
        let now = 1_700_000_000_000i64;

        // First registration succeeds
        assert!(store
            .verify_or_register_subdomain("demo", "tok-1", "s1", now)
            .unwrap());
        // Same token succeeds (takeover allowed)
        assert!(!store
            .verify_or_register_subdomain("demo", "tok-1", "s2", now + 10)
            .unwrap());
        // Wrong token rejected
        assert!(store
            .verify_or_register_subdomain("demo", "wrong", "s3", now + 20)
            .is_err());

        // Insert two events, check monotonic seq
        let e1 = store
            .insert_event(NewEvent {
                event_id: "e1",
                subdomain: "demo",
                method: "POST",
                path: "/webhooks/stripe",
                query: Some("live=0"),
                headers: &[("content-type".into(), "application/json".into())],
                body: br#"{"id":"evt_1"}"#,
                received_at_ms: now,
                expires_at_ms: now + 60_000,
            })
            .unwrap();
        let e2 = store
            .insert_event(NewEvent {
                event_id: "e2",
                subdomain: "demo",
                method: "POST",
                path: "/webhooks/github",
                query: None,
                headers: &[],
                body: br#"{"action":"opened"}"#,
                received_at_ms: now + 100,
                expires_at_ms: now + 10_000,
            })
            .unwrap();
        assert_eq!(e1.seq, 1);
        assert_eq!(e2.seq, 2);
        assert_eq!(store.count_pending("demo", now + 500).unwrap(), 2);

        // Ack e1 as delivered
        assert_eq!(store.mark_attempt("e1", now + 200).unwrap(), 1);
        let st = store.record_ack("e1", Some(200), None, 12, now + 212).unwrap();
        assert_eq!(st, EventStatus::Delivered);
        assert_eq!(store.count_pending("demo", now + 500).unwrap(), 1);

        // Manual reset to pending
        let reset = store.reset_event_to_pending("e1").unwrap().unwrap();
        assert_eq!(reset.status, EventStatus::Pending);
        assert_eq!(store.count_pending("demo", now + 500).unwrap(), 2);

        // Purge expired removes only e2
        let purged = store.purge_expired(now + 20_000).unwrap();
        assert_eq!(purged, 1);
        assert!(store.get_event("e2").unwrap().is_none());
        assert!(store.get_event("e1").unwrap().is_some());
    }
}
