# Pierlink

<p align="center">
  <a href="README.md">English</a> ·
  <strong>Español</strong> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <a href="README.zh-TW.md">繁體中文</a> ·
  <a href="README.ja.md">日本語</a>
</p>

> **Depurador de webhooks y túnel en Rust de alto rendimiento**: subdominio fijo + reemplazo de sesiones zombi + búfer offline en SQLite en el borde (sin perder webhooks) + reenvío con un clic + binario autoalojable.

![Demo de Pierlink](docs/demo.gif)

> **Estado (`v0.1` MVP local):** El túnel principal, el búfer en el borde, el reenvío transparente de respuestas en vivo, el reenvío automático/manual, la interfaz web de inspección integrada y las pruebas de caos con Toxiproxy están implementados y verificados localmente. Las cuentas multitenant en la nube, la facturación y la multiplexación ALPN/SNI en un solo puerto `443` **aún no** están incluidas en este repositorio.

---

## Arquitectura (Workspace de Rust con 3 Crates)

```text
crates/
├── pierlink-proto/   # Tramas del protocolo ([u32 BE len][JSON]), validación y DTOs de API
├── pierlink-edge/    # Servidor relay: túnel TLS/TCP, ingreso HTTPS, búfer SQLite WAL, API de reenvío e interfaz Inspect
└── pierlink-cli/     # Cliente CLI: reconexión con backoff exponencial, watchdog de heartbeat, reenvío HTTP/ACK y comandos events/replay
```

### Funcionalidades implementadas hoy

- **Subdominio fijo y reemplazo de sesiones zombi:** Un nuevo cliente con el mismo subdominio y un token válido reemplaza de forma atómica sesiones inactivas (enviando la trama `Kicked`) para evitar bloqueos tras desconexiones abruptas.
- **Búfer en el borde al menos una vez (SQLite WAL):** Los webhooks entrantes se persisten antes de reenviarse (máximo por defecto `512 KiB`, retención de `24h` con limpieza periódica).
- **Reenvío transparente de respuestas en vivo:** Mientras la CLI está en línea, el código de estado, los encabezados y el cuerpo del servicio local se devuelven sin modificar (compatible con callbacks estrictos como `text/plain` `success` o desafíos `url_verification` de Slack), añadiendo los encabezados `X-Pierlink-Event-Id`, `X-Pierlink-Seq`, `X-Pierlink-Status` y `X-Pierlink-Latency-Ms`.
- **Búfer offline y reenvío automático al reconectar:** Cuando la CLI está sin conexión o agota el tiempo de espera, el borde guarda la solicitud y responde `202 Accepted` (`X-Pierlink-Status: buffered`). Al reconectar, todos los eventos `pending` vigentes se reenvían en orden ascendente de `seq`.
- **Protección contra agujeros negros TCP silenciosos:** Heartbeat ping/pong con watchdog de lectura inactiva (`max(3 * heartbeat, 6s)`) y tiempo límite de escritura por trama (`10s`) para detectar conexiones semiabiertas sin FIN/RST.
- **Reenvío con un clic e interfaz web Inspect integrada:** Interfaz de una sola página sin dependencias servida por `pierlink-edge` en `http://127.0.0.1:9480/`, con actualizaciones incrementales sin parpadeo, resaltado JSON, botón Copy cURL, reenvío individual/por lotes y 5 idiomas (`English`, `Español`, `简体中文`, `繁體中文`, `日本語`).
- **Túnel puro TLS/TCP:** Evita UDP/QUIC para funcionar de forma fiable detrás de firewalls corporativos restrictivos.

---

## Inicio rápido (entorno local sin coste con `*.localtest.me`)

No se requiere dominio público ni VPS: `*.localtest.me` se resuelve automáticamente a `127.0.0.1`.

### 1. Generar certificados TLS comodín locales (se recomienda `mkcert`)

```bash
# Recomendado: instalar mkcert y confiar en la CA local
brew install mkcert && mkcert -install

# Genera ./certs/localtest.me.pem, localtest.me-key.pem y rootCA.pem
./scripts/setup-certs.sh
```

> Si `mkcert` no está instalado, `scripts/setup-certs.sh` usa OpenSSL como alternativa para generar una CA local y un certificado comodín (confía en él con `--cacert certs/rootCA.pem`).

### 2. Ejecutar directamente con Cargo

```bash
# Terminal 1: receptor local simulado de webhooks (:3000)
python3 scripts/mock_receiver.py

# Terminal 2: servidor relay (ingreso HTTPS :8443 / túnel TLS :9443 / API e Inspect UI :9480)
cargo run --bin pierlink-edge

# Terminal 3: cliente CLI conectado por TLS al servidor relay
cargo run --bin pierlink -- connect \
  --relay 127.0.0.1:9443 \
  --server-name relay.localtest.me \
  --subdomain demo \
  --token dev-token \
  --target http://127.0.0.1:3000 \
  --ca-cert certs/rootCA.pem
```

Enviar un webhook de prueba, inspeccionar y reenviar:

```bash
curl --cacert certs/rootCA.pem \
  -X POST "https://demo.localtest.me:8443/webhooks/stripe" \
  -H "Content-Type: application/json" \
  --data @examples/stripe-webhook.json

cargo run --bin pierlink -- status
cargo run --bin pierlink -- events --subdomain demo
cargo run --bin pierlink -- replay <EVENT_ID>
```

Abre **`http://127.0.0.1:9480/`** en tu navegador para usar la interfaz web Inspect & Replay.

> En macOS solo con CommandLineTools (si no se ha aceptado la licencia de Xcode), antepón `DEVELOPER_DIR=/Library/Developer/CommandLineTools` a los comandos de Cargo.

### 3. Pruebas de desconexión/reenvío con Docker Compose y caos con Toxiproxy

```bash
./scripts/setup-certs.sh
docker compose up -d --build

# En vivo -> detener CLI -> almacenar Stripe/GitHub (202) -> reconectar con reenvío automático -> reenvío manual
./scripts/test-disconnect-replay.sh

# Suite de caos con Toxiproxy (latencia/jitter, agujero negro TCP silencioso, TCP RST en plena ráfaga y auditoría de integridad)
./scripts/test-chaos-toxiproxy.sh
```

> Por defecto `Dockerfile` utiliza espejos de USTC para acelerar la compilación en China continental. Para usar las fuentes oficiales globales:
> `docker build --build-arg DEBIAN_MIRROR= --build-arg CARGO_MIRROR_INDEX= .`

### 4. Volver a grabar el GIF / MP4 de demostración

```bash
# Requiere Chrome y ffmpeg; ejecuta el relay, la CLI y un receptor simulado reales en local
./scripts/record_demo.sh
```

---

## API de Administración / Inspección (`http://127.0.0.1:9480`)

| Método | Ruta | Descripción |
| --- | --- | --- |
| `GET` | `/` o `/inspect` | Interfaz web integrada de una sola página (Inspect & Replay) |
| `GET` | `/healthz` | Comprobación de estado |
| `GET` | `/api/sessions` | Listar sesiones activas del túnel |
| `GET` | `/api/events?subdomain=&status=&limit=` | Listar eventos capturados (`all` / `pending` / `delivered` / `failed`) |
| `GET` | `/api/events/:event_id` | Encabezados completos, cuerpo y metadatos de entrega |
| `POST` | `/api/events/:event_id/replay` | Restablecer y reenviar un evento individual (`replay=true`) |
| `POST` | `/api/subdomains/:subdomain/replay-pending?include_failed=true` | Reenvío por lotes de eventos pendientes o fallidos |
| `POST` | `/api/cleanup` | Purgar inmediatamente los eventos caducados |

---

## Licencia

Actualmente bajo la [Licencia MIT](LICENSE) (en línea con `Cargo.toml`).

> **Nota:** La licencia Open-Core puede ajustarse antes de la publicación pública (por ejemplo, `MIT` / `Apache-2.0` para `pierlink-proto` y `pierlink-cli`, o `AGPLv3` para `pierlink-edge`).
