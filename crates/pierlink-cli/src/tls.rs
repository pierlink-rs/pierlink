use anyhow::{bail, Context, Result};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, RootCertStore, SignatureScheme};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio_rustls::TlsConnector;

pub fn build_tls_connector(ca_cert: Option<&Path>, insecure_skip_verify: bool) -> Result<TlsConnector> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());

    let config = if insecure_skip_verify {
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("failed configuring TLS versions")?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoVerifier))
            .with_no_client_auth()
    } else {
        let mut roots = RootCertStore::empty();
        let chosen_ca = ca_cert
            .map(PathBuf::from)
            .or_else(|| {
                let fallback = PathBuf::from("./certs/rootCA.pem");
                if fallback.exists() {
                    Some(fallback)
                } else {
                    None
                }
            });

        if let Some(path) = chosen_ca {
            let f = File::open(&path)
                .with_context(|| format!("failed opening CA cert {}", path.display()))?;
            let mut reader = BufReader::new(f);
            let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
                .collect::<std::result::Result<Vec<_>, _>>()
                .with_context(|| format!("failed parsing CA cert {}", path.display()))?;
            if certs.is_empty() {
                bail!("no certificates found in CA file {}", path.display());
            }
            for c in certs {
                roots.add(c).context("failed adding CA cert to root store")?;
            }
        } else {
            bail!(
                "no CA certificate specified and ./certs/rootCA.pem not found; pass --ca-cert <path> or --insecure-skip-verify"
            );
        }

        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .context("failed configuring TLS versions")?
            .with_root_certificates(roots)
            .with_no_client_auth()
    };

    Ok(TlsConnector::from(Arc::new(config)))
}

pub fn parse_server_name(relay: &str, override_name: Option<&str>) -> Result<ServerName<'static>> {
    let host = match override_name {
        Some(name) => name.to_string(),
        None => relay
            .rsplit_once(':')
            .map(|(h, _)| h)
            .unwrap_or(relay)
            .trim_matches(|c| c == '[' || c == ']')
            .to_string(),
    };
    ServerName::try_from(host.clone())
        .with_context(|| format!("invalid TLS server name '{host}'"))
}

#[derive(Debug)]
struct NoVerifier;

impl ServerCertVerifier for NoVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, TlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, TlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PKCS1_SHA384,
            SignatureScheme::ECDSA_NISTP384_SHA384,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::RSA_PSS_SHA384,
            SignatureScheme::RSA_PSS_SHA512,
            SignatureScheme::ED25519,
        ]
    }
}
