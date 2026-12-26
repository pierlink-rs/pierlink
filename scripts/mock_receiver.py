#!/usr/bin/env python3
"""Minimal zero-dependency local webhook receiver for testing Pierlink."""

import json
import os
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

LOCK = threading.Lock()
RECEIVED = []


class Handler(BaseHTTPRequestHandler):
    def log_message(self, fmt, *args):
        print(f"[receiver] {fmt % args}", flush=True)

    def _handle_webhook(self):
        length = int(self.headers.get("Content-Length", "0"))
        body = self.rfile.read(length) if length > 0 else b""
        record = {
            "received_at": int(time.time() * 1000),
            "method": self.command,
            "path": self.path,
            "event_id": self.headers.get("X-Pierlink-Event-Id"),
            "seq": self.headers.get("X-Pierlink-Seq"),
            "replay": self.headers.get("X-Pierlink-Replay"),
            "attempt": self.headers.get("X-Pierlink-Attempt"),
            "content_type": self.headers.get("Content-Type"),
            "body_preview": body.decode("utf-8", errors="replace")[:500],
            "body_len": len(body),
        }
        with LOCK:
            RECEIVED.append(record)
        print(
            f"[receiver] GOT seq={record['seq']} replay={record['replay']} "
            f"attempt={record['attempt']} {self.command} {self.path} id={record['event_id']}",
            flush=True,
        )

        # Simulate synchronous/strict webhook providers to verify live response passthrough:
        if self.path.startswith("/webhooks/alipay"):
            payload = b"success"
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("X-Mock-Reply", "alipay-ok")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return

        if self.path.startswith("/webhooks/slack-challenge"):
            try:
                parsed = json.loads(body.decode("utf-8"))
                challenge = str(parsed.get("challenge", ""))
            except Exception:
                challenge = ""
            payload = challenge.encode("utf-8")
            self.send_response(200)
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.send_header("X-Mock-Reply", "slack-challenge")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)
            return

        payload = json.dumps({"ok": True, "received_seq": record["seq"]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        if self.path == "/healthz":
            self._send_json(200, {"ok": True})
        elif self.path == "/received":
            with LOCK:
                data = list(RECEIVED)
            self._send_json(200, data)
        else:
            self._handle_webhook()

    def do_POST(self):
        if self.path == "/reset":
            with LOCK:
                RECEIVED.clear()
            self._send_json(200, {"ok": True})
        else:
            self._handle_webhook()

    def do_PUT(self):
        self._handle_webhook()

    def do_DELETE(self):
        self._handle_webhook()

    def _send_json(self, code, obj):
        payload = json.dumps(obj, indent=2).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)


def main():
    port = int(os.environ.get("PORT", "3000"))
    host = os.environ.get("HOST", "0.0.0.0")
    server = ThreadingHTTPServer((host, port), Handler)
    print(f"[receiver] listening on http://{host}:{port}", flush=True)
    server.serve_forever()


if __name__ == "__main__":
    main()
