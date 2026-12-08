use rustls::crypto::{CryptoProvider, ring};
use std::sync::Arc;
use whatsapp_rust_tokio_transport::{Connector, default_tls_connector};

#[test]
fn connector_uses_the_application_provider() {
    // The ring provider is deprecated upstream for lacking post-quantum
    // algorithms; it remains this crate's default provider.
    #[allow(deprecated)]
    ring::default_provider().install_default().unwrap();

    let Connector::Rustls(connector) = default_tls_connector().unwrap() else {
        panic!("expected a rustls connector");
    };
    assert!(Arc::ptr_eq(
        connector.config().crypto_provider(),
        CryptoProvider::get_default().unwrap(),
    ));
}
