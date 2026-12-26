#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

# Pick a working python3 (avoids macOS Xcode license prompt shim when CLT is installed)
if [[ -x /Library/Developer/CommandLineTools/usr/bin/python3 ]]; then
  PY="/Library/Developer/CommandLineTools/usr/bin/python3"
else
  PY="python3"
fi

restore_normal_stack() {
  echo ""
  echo "=== Restoring normal direct stack (cli -> edge:9443) ==="
  docker compose --profile chaos stop toxiproxy >/dev/null 2>&1 || true
  docker compose up -d edge receiver cli >/dev/null 2>&1 || true
}
trap restore_normal_stack EXIT

echo "=== [0] Starting chaos stack with Toxiproxy (heartbeat=2s, timeout=6s, live_ack=2.5s) ==="
PIERLINK_HEARTBEAT_INTERVAL_SECS=2 \
PIERLINK_HEARTBEAT_TIMEOUT_SECS=6 \
PIERLINK_LIVE_ACK_TIMEOUT_MS=2500 \
PIERLINK_CLI_RELAY="toxiproxy:19443" \
PIERLINK_CLI_HEARTBEAT_SECS=2 \
docker compose --profile chaos up -d edge receiver toxiproxy

# Configure Toxiproxy tunnel proxy: 0.0.0.0:19443 -> edge:9443 before starting CLI
"$PY" - <<'PYEOF'
import json, time, urllib.request, urllib.error

TOXI = "http://127.0.0.1:8474"

def req(method, path, data=None):
    body = json.dumps(data).encode() if data is not None else None
    r = urllib.request.Request(
        TOXI + path,
        data=body,
        method=method,
        headers={"Content-Type": "application/json"} if body else {},
    )
    with urllib.request.urlopen(r, timeout=5) as resp:
        raw = resp.read()
        return json.loads(raw) if raw else None

for _ in range(25):
    try:
        req("GET", "/version")
        break
    except Exception:
        time.sleep(0.3)
else:
    raise RuntimeError("Toxiproxy API 127.0.0.1:8474 not reachable")

try:
    req("DELETE", "/proxies/pierlink_tunnel")
except Exception:
    pass

proxy = req("POST", "/proxies", {
    "name": "pierlink_tunnel",
    "listen": "0.0.0.0:19443",
    "upstream": "edge:9443",
    "enabled": True,
})
print(f"[toxiproxy] configured proxy: {proxy['listen']} -> {proxy['upstream']}")
PYEOF

# Now start/recreate CLI routed through toxiproxy:19443
PIERLINK_HEARTBEAT_INTERVAL_SECS=2 \
PIERLINK_HEARTBEAT_TIMEOUT_SECS=6 \
PIERLINK_LIVE_ACK_TIMEOUT_MS=2500 \
PIERLINK_CLI_RELAY="toxiproxy:19443" \
PIERLINK_CLI_HEARTBEAT_SECS=2 \
docker compose --profile chaos up -d --force-recreate cli

# Run the 4-stage chaos & concurrency verification suite
"$PY" - "$ROOT" <<'PYEOF'
import concurrent.futures
import json
import os
import ssl
import statistics
import sys
import threading
import time
import urllib.error
import urllib.request

ROOT = sys.argv[1]
SUBDOMAIN = os.environ.get("SUBDOMAIN", "demo")
ADMIN_URL = os.environ.get("ADMIN_URL", "http://127.0.0.1:9480")
RECEIVER_URL = os.environ.get("RECEIVER_URL", "http://127.0.0.1:3000")
TOXI_URL = os.environ.get("TOXI_URL", "http://127.0.0.1:8474")
INGRESS_HOST_HEADER = f"{SUBDOMAIN}.localtest.me:8443"
INGRESS_BASE = "https://127.0.0.1:8443"
CA_CERT = os.path.join(ROOT, "certs", "rootCA.pem")

SSL_CTX = ssl.create_default_context(cafile=CA_CERT)
SSL_CTX.check_hostname = False  # Connecting to 127.0.0.1 with Host: demo.localtest.me:8443


def http_json(method, url, data=None, headers=None, timeout=12):
    hdrs = dict(headers or {})
    body = None
    if data is not None:
        body = data if isinstance(data, bytes) else json.dumps(data).encode()
        hdrs.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(url, data=body, method=method, headers=hdrs)
    ctx = SSL_CTX if url.startswith("https://") else None
    with urllib.request.urlopen(req, timeout=timeout, context=ctx) as resp:
        raw = resp.read()
        return resp.status, dict(resp.headers), (json.loads(raw) if raw else None)


def clear_toxics():
    _, _, proxy = http_json("GET", f"{TOXI_URL}/proxies/pierlink_tunnel")
    for tox in proxy.get("toxics", []):
        req = urllib.request.Request(
            f"{TOXI_URL}/proxies/pierlink_tunnel/toxics/{tox['name']}",
            method="DELETE",
        )
        urllib.request.urlopen(req, timeout=5).read()


def add_toxic(name, kind, stream, toxicity=1.0, attributes=None):
    return http_json(
        "POST",
        f"{TOXI_URL}/proxies/pierlink_tunnel/toxics",
        {
            "name": name,
            "type": kind,
            "stream": stream,
            "toxicity": toxicity,
            "attributes": attributes or {},
        },
    )


def wait_for_online(timeout_s=15):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        _, _, sessions = http_json("GET", f"{ADMIN_URL}/api/sessions")
        if any(s["subdomain"] == SUBDOMAIN for s in sessions):
            return sessions[0]
        time.sleep(0.3)
    raise AssertionError("Timed out waiting for CLI session to come online")


def wait_for_all_delivered(expected_nonces, timeout_s=20):
    deadline = time.time() + timeout_s
    while time.time() < deadline:
        _, _, received = http_json("GET", f"{RECEIVER_URL}/received")
        got = set()
        for r in received:
            path = r.get("path", "")
            if "nonce=" in path:
                got.add(path.split("nonce=", 1)[1].split("&", 1)[0])
        _, _, pending = http_json("GET", f"{ADMIN_URL}/api/events?subdomain={SUBDOMAIN}&status=pending&limit=200")
        if expected_nonces.issubset(got) and len(pending) == 0:
            return received
        time.sleep(0.35)
    raise AssertionError(f"Timed out waiting for delivery: missing={expected_nonces - got}, pending={len(pending)}")


def send_webhook(nonce, extra_kb=4):
    payload = {
        "id": f"evt_{nonce}",
        "type": "payment_intent.succeeded",
        "nonce": nonce,
        "padding": "x" * (extra_kb * 1024),
    }
    t0 = time.perf_counter()
    req = urllib.request.Request(
        f"{INGRESS_BASE}/webhooks/chaos?nonce={nonce}",
        data=json.dumps(payload).encode(),
        method="POST",
        headers={
            "Host": INGRESS_HOST_HEADER,
            "Content-Type": "application/json",
            "X-Chaos-Nonce": nonce,
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=15, context=SSL_CTX) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            dt_ms = (time.perf_counter() - t0) * 1000.0
            hdrs = {k.lower(): v for k, v in resp.headers.items()}
            return {
                "nonce": nonce,
                "code": resp.status,
                "ms": dt_ms,
                "event_id": hdrs.get("x-pierlink-event-id"),
                "seq": int(hdrs.get("x-pierlink-seq", "0")),
                "pl_status": hdrs.get("x-pierlink-status"),
                "body": raw,
            }
    except urllib.error.HTTPError as e:
        dt_ms = (time.perf_counter() - t0) * 1000.0
        return {"nonce": nonce, "code": e.code, "ms": dt_ms, "error": e.read().decode("utf-8", errors="replace")}


def pct(vals, p):
    s = sorted(vals)
    idx = min(len(s) - 1, max(0, int(round((p / 100.0) * (len(s) - 1)))))
    return s[idx]


# Reset receiver before suite
clear_toxics()
http_json("POST", f"{RECEIVER_URL}/reset")
sess0 = wait_for_online(15)
print(f"[ready] initial session={sess0['session_id']} via toxiproxy ({sess0['remote_addr']})")

all_nonces = set()

# ==============================================================================
# SCENARIO 1: 30 Concurrent Webhooks under High Latency + Jitter (~120ms RTT)
# ==============================================================================
print("\n=== [Scenario 1] 30 Concurrent Webhooks under 120ms ± 40ms Tunnel RTT ===")
add_toxic("lat_up", "latency", "upstream", attributes={"latency": 60, "jitter": 20})
add_toxic("lat_down", "latency", "downstream", attributes={"latency": 60, "jitter": 20})

s1_nonces = [f"s1_{i:02d}_{int(time.time()*1000)}" for i in range(30)]
all_nonces.update(s1_nonces)

t_s1 = time.perf_counter()
with concurrent.futures.ThreadPoolExecutor(max_workers=15) as pool:
    s1_res = list(pool.map(send_webhook, s1_nonces))
s1_wall = time.perf_counter() - t_s1
clear_toxics()

codes_s1 = [r["code"] for r in s1_res]
assert all(c == 200 for c in codes_s1), f"Scenario 1 expected all 200, got: {codes_s1}"
lats_s1 = [r["ms"] for r in s1_res]
print(
    f"  PASS: 30/30 live HTTP 200 | wall={s1_wall:.2f}s ({30/s1_wall:.1f} req/s) | "
    f"p50={pct(lats_s1,50):.0f}ms p95={pct(lats_s1,95):.0f}ms max={max(lats_s1):.0f}ms"
)

# ==============================================================================
# SCENARIO 2: Silent TCP Blackhole (100% packet drop, NO FIN / NO RST)
# ==============================================================================
print("\n=== [Scenario 2] Silent TCP Blackhole (timeout=0, NO FIN/RST) + Zombie Eviction ===")
old_session_id = wait_for_online(10)["session_id"]
add_toxic("blackhole_up", "timeout", "upstream", attributes={"timeout": 0})
add_toxic("blackhole_down", "timeout", "downstream", attributes={"timeout": 0})
print(f"  Injected silent blackhole on session {old_session_id}; sending 10 concurrent webhooks...")

s2_nonces = [f"s2_{i:02d}_{int(time.time()*1000)}" for i in range(10)]
all_nonces.update(s2_nonces)

with concurrent.futures.ThreadPoolExecutor(max_workers=10) as pool:
    s2_res = list(pool.map(send_webhook, s2_nonces))

codes_s2 = [r["code"] for r in s2_res]
assert all(c == 202 for c in codes_s2), f"Scenario 2 expected all 202 buffered during blackhole, got: {codes_s2}"
print("  PASS: 10/10 gracefully degraded to HTTP 202 (buffered) while tunnel was blackholed")

# Wait until heartbeat timeout (6s) evicts the silent half-open session
print("  Waiting for heartbeat watchdog (~6s) to detect silent drop without FIN/RST...")
evicted = False
for _ in range(24):
    _, _, sessions = http_json("GET", f"{ADMIN_URL}/api/sessions")
    if not any(s["session_id"] == old_session_id for s in sessions):
        evicted = True
        break
    time.sleep(0.4)
assert evicted, f"Zombie session {old_session_id} was NOT evicted within timeout!"
print(f"  PASS: Half-open zombie session {old_session_id} evicted by heartbeat watchdog")

# Heal network and verify automatic reconnect + replay of all 10 blackholed events
clear_toxics()
t_heal = time.perf_counter()
new_sess = wait_for_online(15)
wait_for_all_delivered(all_nonces, timeout_s=15)
heal_s = time.perf_counter() - t_heal
assert new_sess["session_id"] != old_session_id
print(
    f"  PASS: CLI auto-reconnected (new session {new_sess['session_id']}) and replayed 10/10 buffered events in {heal_s:.2f}s"
)

# ==============================================================================
# SCENARIO 3: Mid-Burst Hard TCP RST Storm (40 Concurrent Webhooks + reset_peer)
# ==============================================================================
print("\n=== [Scenario 3] 40 Concurrent Webhooks + Mid-Flight TCP RST (reset_peer) ===")
s3_nonces = [f"s3_{i:02d}_{int(time.time()*1000)}" for i in range(40)]
all_nonces.update(s3_nonces)

def inject_mid_burst_rst():
    time.sleep(0.18)
    add_toxic("rst_up", "reset_peer", "upstream", attributes={"timeout": 0})
    add_toxic("rst_down", "reset_peer", "downstream", attributes={"timeout": 0})
    print("  [chaos] Injected TCP RST (reset_peer) mid-burst!")
    time.sleep(1.5)
    clear_toxics()
    print("  [chaos] Cleared TCP RST; allowing reconnect while burst completes...")

chaos_thread = threading.Thread(target=inject_mid_burst_rst, daemon=True)
chaos_thread.start()

with concurrent.futures.ThreadPoolExecutor(max_workers=16) as pool:
    s3_res = list(pool.map(send_webhook, s3_nonces))
chaos_thread.join()

s3_200 = sum(1 for r in s3_res if r["code"] == 200)
s3_202 = sum(1 for r in s3_res if r["code"] == 202)
s3_other = [r for r in s3_res if r["code"] not in (200, 202)]
assert not s3_other, f"Unexpected HTTP status during RST storm: {s3_other}"
print(f"  Burst responses: {s3_200} live (200) + {s3_202} buffered (202), 0 errors (5xx=0)")

received_all = wait_for_all_delivered(all_nonces, timeout_s=20)
print(f"  PASS: All {s3_202} RST-interrupted events automatically replayed upon reconnect")

# ==============================================================================
# SCENARIO 4: Strict Integrity, Ordering & Sequence Continuity Audit
# ==============================================================================
print("\n=== [Scenario 4] Final SQLite & Receiver Integrity Audit (80 Total Webhooks) ===")
_, _, db_events = http_json("GET", f"{ADMIN_URL}/api/events?subdomain={SUBDOMAIN}&limit=200")
chaos_seqs = sorted(
    ev["seq"] for ev in db_events if ev["path"] == "/webhooks/chaos" and ev.get("query", "").startswith("nonce=s")
)
# Filter specifically to the 80 nonces from this run
run_events = [
    ev for ev in db_events
    if ev.get("query") and ev["query"].replace("nonce=", "") in all_nonces
]
assert len(run_events) == 80, f"Expected 80 events in SQLite, found {len(run_events)}"
not_delivered = [ev for ev in run_events if ev["status"] != "delivered"]
assert not not_delivered, f"Found non-delivered events: {not_delivered}"

seqs = sorted(ev["seq"] for ev in run_events)
expected_seqs = list(range(seqs[0], seqs[0] + 80))
assert seqs == expected_seqs, f"Sequence gap detected! {seqs[:5]}..{seqs[-5:]}"

got_nonces = [
    r["path"].split("nonce=", 1)[1].split("&", 1)[0]
    for r in received_all
    if "nonce=" in r.get("path", "")
]
unique_got = set(got_nonces)
assert all_nonces.issubset(unique_got), f"Missing nonces at receiver: {all_nonces - unique_got}"

print(f"  PASS: 80/80 events persisted & delivered | seq range #{seqs[0]}..#{seqs[-1]} contiguous (0 gaps)")
print(f"  PASS: Receiver verified {len(all_nonces)}/80 unique nonces (0% packet loss)")
print("\nALL CHAOS & CONCURRENCY TESTS PASSED!")
PYEOF
