//! The one place that picks the TLS crypto backend.
//!
//! rustls deprecates `ring` because it has no post-quantum key exchange. We stay on it on
//! purpose: it is what every platform we cross-compile to already builds and ships with.

use rustls::{ClientConfig, ConfigBuilder, ServerConfig, WantsVerifier};
use std::sync::{Arc, Once};

#[allow(deprecated)]
fn provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Sets the process-wide default, which reqwest needs. Safe to call repeatedly.
pub(crate) fn install_default_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // Fails only when some other library already installed one, which is fine.
        let _ = provider().install_default();
    });
}

pub(crate) fn client_config() -> ConfigBuilder<ClientConfig, WantsVerifier> {
    ClientConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
}

pub(crate) fn server_config() -> ConfigBuilder<ServerConfig, WantsVerifier> {
    ServerConfig::builder_with_provider(Arc::new(provider()))
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
}
