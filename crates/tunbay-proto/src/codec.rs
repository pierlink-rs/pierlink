use crate::types::MAX_FRAME_BYTES;
use serde::{de::DeserializeOwned, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("connection closed cleanly (EOF)")]
    Eof,
    #[error("frame length {0} exceeds maximum {MAX_FRAME_BYTES} bytes")]
    FrameTooLarge(usize),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json codec error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Writes a length-prefixed JSON frame: `[u32 big-endian length][UTF-8 JSON payload]`.
pub async fn write_frame<W, T>(writer: &mut W, frame: &T) -> Result<(), CodecError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = serde_json::to_vec(frame)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(CodecError::FrameTooLarge(payload.len()));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads a single length-prefixed JSON frame. Returns `CodecError::Eof` when the peer closes
/// cleanly on a frame boundary.
pub async fn read_frame<R, T>(reader: &mut R) -> Result<T, CodecError>
where
    R: AsyncRead + Unpin,
    T: DeserializeOwned,
{
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Err(CodecError::Eof),
        Err(e) => return Err(CodecError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Err(CodecError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "zero-length frame",
        )));
    }
    if len > MAX_FRAME_BYTES {
        return Err(CodecError::FrameTooLarge(len));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    let frame = serde_json::from_slice(&payload)?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{ClientFrame, ServerFrame};

    #[tokio::test]
    async fn roundtrip_frames_over_duplex() {
        let (mut client, mut server) = tokio::io::duplex(4096);

        let hello = ClientFrame::Hello {
            protocol_version: 1,
            subdomain: "demo".into(),
            token: "secret".into(),
            client_version: "0.1.0".into(),
            resume_from_seq: Some(42),
        };
        write_frame(&mut client, &hello).await.unwrap();
        let decoded: ClientFrame = read_frame(&mut server).await.unwrap();
        match decoded {
            ClientFrame::Hello {
                subdomain,
                resume_from_seq,
                ..
            } => {
                assert_eq!(subdomain, "demo");
                assert_eq!(resume_from_seq, Some(42));
            }
            _ => panic!("unexpected frame variant"),
        }

        let welcome = ServerFrame::Welcome {
            session_id: "sess-1".into(),
            subdomain: "demo".into(),
            public_url: "https://demo.localtest.me:8443".into(),
            replaced_session_id: None,
            heartbeat_interval_secs: 5,
            pending_count: 3,
        };
        write_frame(&mut server, &welcome).await.unwrap();
        let decoded_srv: ServerFrame = read_frame(&mut client).await.unwrap();
        match decoded_srv {
            ServerFrame::Welcome { pending_count, .. } => assert_eq!(pending_count, 3),
            _ => panic!("unexpected server frame variant"),
        }

        let ack = ClientFrame::WebhookAck {
            event_id: "evt-1".into(),
            status_code: Some(201),
            error: None,
            latency_ms: 7,
            resp_headers: Some(vec![("content-type".into(), "text/plain".into())]),
            resp_body_b64: Some("c3VjY2Vzcw==".into()),
        };
        write_frame(&mut client, &ack).await.unwrap();
        let decoded_ack: ClientFrame = read_frame(&mut server).await.unwrap();
        match decoded_ack {
            ClientFrame::WebhookAck {
                status_code,
                resp_headers,
                resp_body_b64,
                ..
            } => {
                assert_eq!(status_code, Some(201));
                assert_eq!(resp_headers.unwrap()[0].1, "text/plain");
                assert_eq!(resp_body_b64.as_deref(), Some("c3VjY2Vzcw=="));
            }
            _ => panic!("unexpected ack variant"),
        }
    }
}
