use rustls::crypto::{CryptoProvider, ring};
use std::sync::Arc;
use whatsapp_rust_ureq_http_client::UreqHttpClient;

#[test]
fn agent_tls_config_uses_the_application_provider() {
    // The ring provider is deprecated upstream for lacking post-quantum
    // algorithms; it remains this crate's default provider.
    #[allow(deprecated)]
    ring::default_provider().install_default().unwrap();

    let config = UreqHttpClient::tls_config_builder().build();
    let provider = config
        .unversioned_rustls_crypto_provider()
        .as_ref()
        .unwrap();
    assert!(Arc::ptr_eq(
        provider,
        CryptoProvider::get_default().unwrap()
    ));
}
