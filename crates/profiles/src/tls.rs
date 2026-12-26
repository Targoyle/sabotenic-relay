use std::sync::Arc;

use rustls::crypto::CryptoProvider;
use rustls::crypto::ring::{self, kx_group};
use rustls::{ClientConfig, RootCertStore};

const HTTP_1_1: &[u8] = b"http/1.1";

pub fn client_config(roots: RootCertStore) -> Result<Arc<ClientConfig>, rustls::Error> {
    let mut config = ClientConfig::builder_with_provider(Arc::new(crypto_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![HTTP_1_1.to_vec()];
    Ok(Arc::new(config))
}

#[expect(deprecated)]
fn crypto_provider() -> CryptoProvider {
    CryptoProvider {
        kx_groups: vec![kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1],
        ..ring::default_provider()
    }
}

#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
#[error("cannot find any trusted certificate on this system")]
pub struct NoTrustedCertificate;

#[cfg(unix)]
pub fn system_roots() -> Result<RootCertStore, NoTrustedCertificate> {
    let found = rustls_native_certs::load_native_certs();
    for error in &found.errors {
        tracing::warn!(%error, "cannot read some of the trusted certificates");
    }
    let mut roots = RootCertStore::empty();
    let (added, ignored) = roots.add_parsable_certificates(found.certs);
    tracing::debug!(added, ignored, "read the trusted certificates");
    if roots.is_empty() {
        return Err(NoTrustedCertificate);
    }
    Ok(roots)
}
