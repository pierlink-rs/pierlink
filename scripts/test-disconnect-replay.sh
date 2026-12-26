#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SUBDOMAIN="${SUBDOMAIN:-demo}"
TOKEN="${TOKEN:-dev-token}"
INGRESS_URL="https://${SUBDOMAIN}.localtest.me:8443"
ADMIN_URL="${ADMIN_URL:-http://127.0.0.1:9480}"
RECEIVER_URL="http://127.0.0.1:3000"
CA_CERT="${ROOT}/certs/rootCA.pem"

echo "=== 1. Health checks ==="
curl -sf "$ADMIN_URL/healthz" >/dev/null
curl -sf "$RECEIVER_URL/healthz" >/dev/null
curl -sf --cacert "$CA_CERT" --resolve "${SUBDOMAIN}.localtest.me:8443:127.0.0.1" "${INGRESS_URL}/_health" >/dev/null
curl -sf -X POST "$RECEIVER_URL/reset" >/dev/null
echo "OK"

echo "=== 2. Send LIVE Stripe webhook (expect HTTP 200 + proxied receiver JSON) ==="
HDR_FILE="$(mktemp)"
BODY1="$(curl -sS -D "$HDR_FILE" --cacert "$CA_CERT" \
  --resolve "${SUBDOMAIN}.localtest.me:8443:127.0.0.1" \
  -X POST "${INGRESS_URL}/webhooks/stripe" \
  -H "Content-Type: application/json" \
  -H "Stripe-Signature: t=1700000000,v1=localtest" \
  --data @"${ROOT}/examples/stripe-webhook.json")"
echo "$BODY1"
EVENT_ID_1="$(grep -i '^x-pierlink-event-id:' "$HDR_FILE" | awk '{print $2}' | tr -d '\r')"
grep -i '^x-pierlink-' "$HDR_FILE" || true
rm -f "$HDR_FILE"

echo "=== 2b. Verify live response passthrough (Alipay text/plain 'success') ==="
curl -i -sS --cacert "$CA_CERT" \
  --resolve "${SUBDOMAIN}.localtest.me:8443:127.0.0.1" \
  -X POST "${INGRESS_URL}/webhooks/alipay" \
  -H "Content-Type: application/x-www-form-urlencoded" \
  --data "trade_status=TRADE_SUCCESS"
echo ""

echo "=== 3. Stop CLI container (simulate network disconnect) ==="
docker compose -f "${ROOT}/docker-compose.yml" stop cli
sleep 2

echo "=== 4. Send 2 webhooks while OFFLINE (expect HTTP 202 buffered) ==="
curl -sS -w '\nHTTP %{http_code}\n' --cacert "$CA_CERT" \
  --resolve "${SUBDOMAIN}.localtest.me:8443:127.0.0.1" \
  -X POST "${INGRESS_URL}/webhooks/stripe?offline=1" \
  -H "Content-Type: application/json" \
  --data @"${ROOT}/examples/stripe-webhook.json"

curl -sS -w '\nHTTP %{http_code}\n' --cacert "$CA_CERT" \
  --resolve "${SUBDOMAIN}.localtest.me:8443:127.0.0.1" \
  -X POST "${INGRESS_URL}/webhooks/github?offline=2" \
  -H "Content-Type: application/json" \
  -H "X-GitHub-Event: push" \
  --data @"${ROOT}/examples/github-webhook.json"

echo "=== 5. Check pending events in edge SQLite ==="
curl -sS "${ADMIN_URL}/api/events?subdomain=${SUBDOMAIN}&status=pending" | python3 -m json.tool

echo "=== 6. Restart CLI container (expect automatic replay of missed events) ==="
docker compose -f "${ROOT}/docker-compose.yml" start cli
sleep 3

echo "=== 7. Trigger manual one-click replay of event #1 ==="
curl -sS -X POST "${ADMIN_URL}/api/events/${EVENT_ID_1}/replay" | python3 -m json.tool
sleep 1

echo "=== 8. Inspect received events on local target ==="
curl -sS "${RECEIVER_URL}/received" | python3 -m json.tool
