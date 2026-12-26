#!/usr/bin/env bash
set -euo pipefail

CERT_DIR="$(cd "$(dirname "$0")/.." && pwd)/certs"
mkdir -p "$CERT_DIR"

MODE="auto"
if [[ "${1:-}" == "--self-signed" ]]; then
  MODE="openssl"
elif [[ "${1:-}" == "--mkcert" ]]; then
  MODE="mkcert"
fi

generate_with_mkcert() {
  echo "[certs] Using mkcert..."
  if [[ "${INSTALL_CA:-0}" == "1" ]]; then
    mkcert -install
  fi
  CAROOT="$(mkcert -CAROOT)"
  if [[ ! -f "$CAROOT/rootCA.pem" ]]; then
    echo "[certs] mkcert root CA not found yet, running 'mkcert -install'..."
    mkcert -install
    CAROOT="$(mkcert -CAROOT)"
  fi
  mkcert \
    -cert-file "$CERT_DIR/localtest.me.pem" \
    -key-file "$CERT_DIR/localtest.me-key.pem" \
    "*.localtest.me" "localtest.me" "localhost" "127.0.0.1" "::1"
  cp "$CAROOT/rootCA.pem" "$CERT_DIR/rootCA.pem"
  echo "[certs] Generated mkcert certs in $CERT_DIR"
}

generate_with_openssl() {
  echo "[certs] Using OpenSSL fallback (local dev CA + *.localtest.me wildcard)..."
  TMP_EXT="$CERT_DIR/.san.cnf"
  cat > "$TMP_EXT" <<'EOF'
[req]
distinguished_name = dn
req_extensions = v3_req
prompt = no

[dn]
CN = *.localtest.me

[v3_req]
basicConstraints = CA:FALSE
keyUsage = digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = @alt_names

[alt_names]
DNS.1 = *.localtest.me
DNS.2 = localtest.me
DNS.3 = localhost
IP.1 = 127.0.0.1
IP.2 = ::1
EOF

  # Local Root CA
  openssl genrsa -out "$CERT_DIR/rootCA-key.pem" 2048 2>/dev/null
  openssl req -x509 -new -nodes \
    -key "$CERT_DIR/rootCA-key.pem" \
    -sha256 -days 365 \
    -subj "/CN=Pierlink Local Dev CA" \
    -addext "basicConstraints=critical,CA:TRUE" \
    -addext "keyUsage=critical,keyCertSign,cRLSign" \
    -out "$CERT_DIR/rootCA.pem" 2>/dev/null

  # Server cert signed by local CA
  openssl genrsa -out "$CERT_DIR/localtest.me-key.pem" 2048 2>/dev/null
  openssl req -new \
    -key "$CERT_DIR/localtest.me-key.pem" \
    -config "$TMP_EXT" \
    -out "$CERT_DIR/localtest.me.csr" 2>/dev/null
  openssl x509 -req \
    -in "$CERT_DIR/localtest.me.csr" \
    -CA "$CERT_DIR/rootCA.pem" \
    -CAkey "$CERT_DIR/rootCA-key.pem" \
    -CAcreateserial \
    -out "$CERT_DIR/localtest.me.pem" \
    -days 365 -sha256 \
    -extensions v3_req \
    -extfile "$TMP_EXT" 2>/dev/null

  rm -f "$TMP_EXT" "$CERT_DIR/localtest.me.csr" "$CERT_DIR/rootCA.srl"
  echo "[certs] Generated OpenSSL dev certs in $CERT_DIR (trust with --cacert certs/rootCA.pem)"
}

if [[ "$MODE" == "mkcert" ]]; then
  generate_with_mkcert
elif [[ "$MODE" == "openssl" ]]; then
  generate_with_openssl
elif command -v mkcert >/dev/null 2>&1; then
  generate_with_mkcert
else
  echo "[certs] mkcert not found. Install it with: brew install mkcert && mkcert -install"
  echo "[certs] Falling back to OpenSSL local CA (use --cacert certs/rootCA.pem with curl / pierlink)..."
  generate_with_openssl
fi

ls -la "$CERT_DIR"
