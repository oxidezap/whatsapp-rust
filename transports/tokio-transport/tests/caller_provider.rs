use rustls::crypto::{CryptoProvider, ring};
use std::sync::Arc;
use whatsapp_rust_tokio_transport::{Connector, default_tls_connector};

#[test]
fn connector_uses_the_application_provider() {
    ring::default_provider().install_default().unwrap();

    let Connector::Rustls(connector) = default_tls_connector().unwrap() else {
        panic!("expected a rustls connector");
    };
    assert!(Arc::ptr_eq(
        connector.config().crypto_provider(),
        CryptoProvider::get_default().unwrap(),
    ));
}
