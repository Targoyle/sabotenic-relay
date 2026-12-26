use std::sync::{Arc, LazyLock};

use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, IsCa, KeyPair};
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::{ClientConfig, RootCertStore, ServerConfig};
use sabotenic_profiles::tls;

struct Authority(CertifiedIssuer<'static, KeyPair>);

static TRUSTED: LazyLock<Authority> = LazyLock::new(Authority::new);
static UNKNOWN: LazyLock<Authority> = LazyLock::new(Authority::new);

impl Authority {
    fn new() -> Self {
        let mut params = CertificateParams::new(Vec::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let key = KeyPair::generate().unwrap();
        Self(CertifiedIssuer::self_signed(params, key).unwrap())
    }

    fn server_for(&self, names: &[&str]) -> Arc<ServerConfig> {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let key = KeyPair::generate().unwrap();
        let params = CertificateParams::new(names).unwrap();
        let certificate = params.signed_by(&key, &self.0).unwrap();
        let chain = vec![CertificateDer::from(certificate.der().to_vec())];
        let key = PrivateKeyDer::try_from(key.serialize_der()).unwrap();
        let provider = client_trusting_test_authority().crypto_provider().clone();
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(chain, key)
            .unwrap();
        Arc::new(config)
    }
}

pub fn trusted_pem() -> String {
    TRUSTED.0.pem()
}

pub fn client_trusting_test_authority() -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.add(TRUSTED.0.der().clone()).unwrap();
    tls::client_config(roots).unwrap()
}

pub fn trusted_server() -> Arc<ServerConfig> {
    static SERVER: LazyLock<Arc<ServerConfig>> =
        LazyLock::new(|| TRUSTED.server_for(&["localhost", "127.0.0.1"]));
    SERVER.clone()
}

pub fn server_with_unknown_authority() -> Arc<ServerConfig> {
    UNKNOWN.server_for(&["localhost", "127.0.0.1"])
}

pub fn server_with_another_name() -> Arc<ServerConfig> {
    TRUSTED.server_for(&["another.example"])
}
