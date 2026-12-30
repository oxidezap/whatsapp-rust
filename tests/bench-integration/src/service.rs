//! Only the paced multi-account run needs the bulk provisioning service.
//! Its fixed control address and media resolver stay inside loopback.
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use ureq::{
    Agent,
    unversioned::{
        resolver::{ResolvedSocketAddrs, Resolver},
        transport::DefaultConnector,
    },
};
use whatsapp_rust::http::UreqHttpClient;

const CONTROL: &str = "http://127.0.0.1:8080/control";

pub(super) async fn request<T: serde::de::DeserializeOwned + Send + 'static>(
    input: Value,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let agent = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .new_agent();
        let mut response = agent
            .post(CONTROL)
            .content_type("application/json")
            .send(input.to_string().as_bytes())?;
        ensure!(
            response.status().is_success(),
            "provisioning request refused"
        );
        let data = response
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_vec()?;
        Ok(serde_json::from_slice(&data)?)
    })
    .await?
}

#[derive(Debug)]
struct LocalMedia(u16);
impl Resolver for LocalMedia {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _: &ureq::config::Config,
        _: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().ok_or(ureq::Error::HostNotFound)?;
        if host != "127.0.0.1" && !host.ends_with(".whatsapp.net") {
            return Err(ureq::Error::HostNotFound);
        }
        let mut addrs = self.empty();
        addrs.push(SocketAddr::from(([127, 0, 0, 1], self.0)));
        Ok(addrs)
    }
}

pub struct Bulk {
    roots: ureq::tls::RootCerts,
    media: u16,
}

impl Bulk {
    pub async fn local() -> Result<Self> {
        #[derive(Deserialize)]
        struct Info {
            chat: String,
            media: u16,
            ca: String,
        }
        let info: Info = request(json!({"op":"info"})).await?;
        ensure!(
            info.chat == "ws://127.0.0.1:8080/ws/chat" && info.media != 0,
            "unexpected loopback service"
        );
        let roots = ureq::tls::RootCerts::new_with_certs(&[ureq::tls::Certificate::from_pem(
            info.ca.as_bytes(),
        )?]);
        Ok(Self {
            roots,
            media: info.media,
        })
    }
    pub(super) fn http(&self) -> UreqHttpClient {
        let tls = UreqHttpClient::tls_config_builder()
            .disable_verification(false)
            .root_certs(self.roots.clone())
            .build();
        let cfg = Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .input_buffer_size(16384)
            .output_buffer_size(16384)
            .max_idle_connections(3)
            .max_idle_connections_per_host(2)
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_global(Some(Duration::from_secs(60)))
            .tls_config(tls)
            .build();
        UreqHttpClient::with_agent(Agent::with_parts(
            cfg,
            DefaultConnector::default(),
            LocalMedia(self.media),
        ))
    }
}

pub(super) async fn scan(code: String) -> Result<()> {
    request::<Value>(json!({"op":"link","code":code})).await?;
    Ok(())
}
