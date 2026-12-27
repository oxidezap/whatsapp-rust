//! Media connection IQ specification.
//!
//! Wire format:
//! ```xml
//! <!-- Request -->
//! <iq xmlns="w:m" type="set" to="s.whatsapp.net" id="...">
//!   <media_conn/>
//! </iq>
//!
//! <!-- Response -->
//! <iq from="s.whatsapp.net" id="..." type="result">
//!   <media_conn auth="..." ttl="..." max_buckets="...">
//!     <host hostname="mmg.whatsapp.net"/>
//!     <host hostname="mmg-fna.whatsapp.net"/>
//!   </media_conn>
//! </iq>
//! ```

use crate::WireEnum;
use crate::iq::spec::IqSpec;
use crate::protocol::ProtocolNode;
use crate::request::InfoQuery;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Server};
use wacore_binary::{Node, NodeContent, NodeRef};

#[derive(thiserror::Error)]
#[non_exhaustive]
pub enum MediaConnParseError {
    #[error("expected <{expected}>, got <{actual}>")]
    UnexpectedTag {
        expected: &'static str,
        actual: String,
    },
    #[error("missing hostname attribute")]
    MissingHostname,
    #[error("missing auth attribute")]
    MissingAuth,
    #[error("Missing media_conn node in response")]
    MissingResponseNode,
    #[error("Missing 'auth' attribute in media_conn response")]
    MissingResponseAuth,
    // A formatted message, not the typed error. `ProtocolNodeError` carries a
    // `BinaryError` with an `io::Error`, which is not `UnwindSafe`. Storing it
    // typed would remove `UnwindSafe` from this enum.
    #[error("{0}")]
    Node(String),
}

impl crate::protocol::ProtocolNodeErrorFactory for MediaConnParseError {
    fn from_node_error(_tag: &'static str, error: crate::protocol::ProtocolNodeError) -> Self {
        match error {
            crate::protocol::ProtocolNodeError::MissingAttribute { name: "auth" } => {
                Self::MissingAuth
            }
            crate::protocol::ProtocolNodeError::UnexpectedTag { expected, actual } => {
                Self::UnexpectedTag { expected, actual }
            }
            other => Self::Node(other.to_string()),
        }
    }
}

debug_as_display!(MediaConnParseError);

/// Media host classification. Unrecognized wire values remain available in
/// [`HostType::Other`]; future releases may recognize additional classifications.
///
/// ```
/// use wacore::iq::mediaconn::HostType;
/// let host_type = HostType::from("future-host");
/// assert_eq!(host_type.as_str(), "future-host");
/// match host_type {
///     HostType::Other(value) => assert_eq!(value, "future-host"),
///     _ => panic!("unexpected classification"),
/// }
/// ```
/// An exhaustive downstream match would prevent recognizing new host types:
/// ```compile_fail
/// use wacore::iq::mediaconn::HostType;
/// fn exhaustive(host: HostType) {
///     match host {
///         HostType::Primary | HostType::Fallback | HostType::Other(_) => {}
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, WireEnum)]
#[non_exhaustive]
pub enum HostType {
    #[wire = "primary"]
    #[wire_default]
    Primary,
    #[wire = "fallback"]
    Fallback,
    #[wire_fallback]
    Other(String),
}

/// Media connection host information.
///
/// Hosts are sorted primary-first by `MediaConnSpec::parse_response`.
/// WA Web: `mapParsedMediaConn` categorizes hosts as `"primary"` or `"fallback"`.
#[derive(Debug, Clone)]
pub struct MediaConnHost {
    pub hostname: String,
    /// Determines retry order: primary hosts are tried first.
    pub host_type: HostType,
    /// Fallback hostname to try if this host fails.
    pub fallback_hostname: Option<String>,
}

impl MediaConnHost {
    /// Create a host with just a hostname (defaults to primary, no fallback).
    pub fn new(hostname: String) -> Self {
        Self {
            hostname,
            host_type: HostType::Primary,
            fallback_hostname: None,
        }
    }
}

/// Which transfers a media host serves, from its `<upload>`/`<download>`
/// children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MediaHostCapabilities {
    Neither,
    UploadOnly,
    DownloadOnly,
    UploadAndDownload,
}

impl MediaHostCapabilities {
    pub fn allows_upload(self) -> bool {
        matches!(self, Self::UploadOnly | Self::UploadAndDownload)
    }

    pub fn allows_download(self) -> bool {
        matches!(self, Self::DownloadOnly | Self::UploadAndDownload)
    }

    fn from_children(upload: bool, download: bool) -> Self {
        match (upload, download) {
            (true, true) => Self::UploadAndDownload,
            (true, false) => Self::UploadOnly,
            (false, true) => Self::DownloadOnly,
            (false, false) => Self::Neither,
        }
    }
}

/// Extended media connection host with all attributes (for server-side responses).
#[derive(Debug, Clone)]
pub struct MediaConnHostExtended {
    pub hostname: String,
    pub host_type: HostType,
    pub fallback_hostname: Option<String>,
    pub ip4: Option<String>,
    pub ip6: Option<String>,
    pub fallback_ip4: Option<String>,
    pub fallback_ip6: Option<String>,
    pub capabilities: MediaHostCapabilities,
    pub download_categories: Vec<String>,
    pub download_buckets: Vec<String>,
}

impl MediaConnHostExtended {
    /// Create a simple host (for fallback hosts).
    pub fn simple(hostname: String, host_type: HostType) -> Self {
        Self {
            hostname,
            host_type,
            fallback_hostname: None,
            ip4: None,
            ip6: None,
            fallback_ip4: None,
            fallback_ip6: None,
            capabilities: MediaHostCapabilities::Neither,
            download_categories: Vec::new(),
            download_buckets: Vec::new(),
        }
    }

    /// Create a primary host with upload/download capabilities.
    pub fn primary(
        hostname: String,
        fallback_hostname: String,
        ip4: String,
        ip6: String,
        download_categories: Vec<String>,
        download_buckets: Vec<String>,
    ) -> Self {
        Self {
            hostname,
            host_type: HostType::Primary,
            fallback_hostname: Some(fallback_hostname),
            fallback_ip4: Some(ip4.clone()),
            fallback_ip6: Some(ip6.clone()),
            ip4: Some(ip4),
            ip6: Some(ip6),
            capabilities: MediaHostCapabilities::UploadAndDownload,
            download_categories,
            download_buckets,
        }
    }
}

impl ProtocolNode for MediaConnHostExtended {
    type Error = MediaConnParseError;

    fn tag(&self) -> &'static str {
        "host"
    }

    fn into_node(self) -> Node {
        let mut builder = NodeBuilder::new("host")
            .attr("hostname", &self.hostname)
            .attr("type", self.host_type.as_str());

        if let Some(ref fallback_hostname) = self.fallback_hostname {
            builder = builder.attr("fallback_hostname", fallback_hostname);
        }
        if let Some(ref ip4) = self.ip4 {
            builder = builder.attr("ip4", ip4);
        }
        if let Some(ref ip6) = self.ip6 {
            builder = builder.attr("ip6", ip6);
        }
        if let Some(ref fallback_ip4) = self.fallback_ip4 {
            builder = builder.attr("fallback_ip4", fallback_ip4);
        }
        if let Some(ref fallback_ip6) = self.fallback_ip6 {
            builder = builder.attr("fallback_ip6", fallback_ip6);
        }

        // Build children nodes if upload/download are enabled
        let mut children = Vec::new();

        if self.capabilities.allows_upload() {
            children.push(NodeBuilder::new("upload").build());
        }

        if self.capabilities.allows_download() {
            // Build download categories
            let download_cat_nodes: Vec<Node> = self
                .download_categories
                .iter()
                .map(|cat| NodeBuilder::new_dynamic(cat.clone()).build())
                .collect();

            // Build download buckets
            let download_bucket_nodes: Vec<Node> = self
                .download_buckets
                .iter()
                .map(|bucket| NodeBuilder::new_dynamic(bucket.clone()).build())
                .collect();

            children.push(
                NodeBuilder::new("download")
                    .children(download_cat_nodes)
                    .build(),
            );

            if !download_bucket_nodes.is_empty() {
                children.push(
                    NodeBuilder::new("download_buckets")
                        .children(download_bucket_nodes)
                        .build(),
                );
            }
        }

        if !children.is_empty() {
            builder = builder.children(children);
        }

        builder.build()
    }

    fn try_from_node_ref(node: &NodeRef<'_>) -> Result<Self, Self::Error> {
        if node.tag != "host" {
            return Err(MediaConnParseError::UnexpectedTag {
                expected: "host",
                actual: node.tag.to_string(),
            });
        }

        let mut attrs = node.attrs();
        let hostname = attrs
            .optional_string("hostname")
            .ok_or(MediaConnParseError::MissingHostname)?
            .into_owned();
        let host_type = attrs
            .optional_string("type")
            .map(|s| HostType::from(s.as_ref()))
            .unwrap_or(HostType::Primary);

        Ok(Self {
            hostname,
            host_type,
            fallback_hostname: attrs
                .optional_string("fallback_hostname")
                .map(|s| s.into_owned()),
            ip4: attrs.optional_string("ip4").map(|s| s.into_owned()),
            ip6: attrs.optional_string("ip6").map(|s| s.into_owned()),
            fallback_ip4: attrs
                .optional_string("fallback_ip4")
                .map(|s| s.into_owned()),
            fallback_ip6: attrs
                .optional_string("fallback_ip6")
                .map(|s| s.into_owned()),
            capabilities: MediaHostCapabilities::from_children(
                node.get_optional_child("upload").is_some(),
                node.get_optional_child("download").is_some(),
            ),
            download_categories: node
                .get_optional_child("download")
                .and_then(|d| d.children())
                .map(|children| children.iter().map(|c| c.tag.to_string()).collect())
                .unwrap_or_default(),
            download_buckets: node
                .get_optional_child("download_buckets")
                .and_then(|d| d.children())
                .map(|children| children.iter().map(|c| c.tag.to_string()).collect())
                .unwrap_or_default(),
        })
    }
}

/// Media connection response containing auth token and hosts.
#[derive(Clone)]
pub struct MediaConnResponse {
    pub auth: String,
    pub ttl: u64,
    pub auth_ttl: Option<u64>,
    pub max_buckets: Option<u64>,
    pub hosts: Vec<MediaConnHost>,
}

/// Extended media connection response with all server-side attributes.
#[derive(Clone, crate::ProtocolNode)]
#[protocol(tag = "media_conn", error = "MediaConnParseError", empty_children)]
pub struct MediaConnResponseExtended {
    #[attr(name = "auth")]
    pub auth: String,
    #[attr(name = "ttl", u64, default = "0")]
    pub ttl: u64,
    #[attr(name = "auth_ttl", u64, optional)]
    pub auth_ttl: Option<u64>,
    #[attr(name = "max_buckets", u64, optional)]
    pub max_buckets: Option<u64>,
    #[attr(name = "ip_token", optional)]
    pub ip_token: Option<String>,
    #[attr(name = "set_ip_token", u64, optional)]
    pub set_ip_token: Option<u64>,
    #[child(name = "host")]
    pub hosts: Vec<MediaConnHostExtended>,
}

impl std::fmt::Debug for MediaConnResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaConnResponse")
            .field("auth", &"[REDACTED]")
            .field("ttl", &self.ttl)
            .field("auth_ttl", &self.auth_ttl)
            .field("max_buckets", &self.max_buckets)
            .field("hosts", &self.hosts)
            .finish()
    }
}

impl std::fmt::Debug for MediaConnResponseExtended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaConnResponseExtended")
            .field("auth", &"[REDACTED]")
            .field("ttl", &self.ttl)
            .field("auth_ttl", &self.auth_ttl)
            .field("max_buckets", &self.max_buckets)
            .field("ip_token", &self.ip_token.as_ref().map(|_| "[REDACTED]"))
            .field("set_ip_token", &self.set_ip_token)
            .field("hosts", &self.hosts)
            .finish()
    }
}

impl MediaConnResponseExtended {
    /// Create a simple media conn response for mock servers.
    pub fn mock(auth: String, ttl: u64, hosts: Vec<MediaConnHostExtended>) -> Self {
        Self {
            auth,
            ttl,
            auth_ttl: Some(21600), // 6 hours
            max_buckets: Some(12),
            ip_token: Some("MOCK_IP_TOKEN".to_string()),
            set_ip_token: Some(1),
            hosts,
        }
    }
}

/// Requests media server connection details (auth token and hosts).
#[derive(Debug, Clone, Default)]
pub struct MediaConnSpec;

impl MediaConnSpec {
    pub fn new() -> Self {
        Self
    }
}

impl IqSpec for MediaConnSpec {
    type Response = MediaConnResponse;
    type Error = MediaConnParseError;

    fn build_iq(&self) -> InfoQuery<'static> {
        let media_conn_node = NodeBuilder::new("media_conn").build();

        InfoQuery::set(
            "w:m",
            Jid::new("", Server::Pn),
            Some(NodeContent::Nodes(vec![media_conn_node])),
        )
    }

    fn parse_response(&self, response: &NodeRef<'_>) -> Result<Self::Response, Self::Error> {
        let media_conn_node = response
            .get_optional_child("media_conn")
            .ok_or(MediaConnParseError::MissingResponseNode)?;

        let mut attrs = media_conn_node.attrs();
        let auth = attrs
            .optional_string("auth")
            .ok_or(MediaConnParseError::MissingResponseAuth)?
            .to_string();
        let ttl = attrs.optional_u64("ttl").unwrap_or(0);
        let auth_ttl = attrs.optional_u64("auth_ttl");
        let max_buckets = attrs.optional_u64("max_buckets");

        // Parse extended host info (type, fallback) and map to MediaConnHost.
        // Sort: primary hosts first, fallback hosts second (matches WA Web's mapParsedMediaConn).
        let mut hosts: Vec<MediaConnHost> = media_conn_node
            .get_children_by_tag("host")
            .filter_map(|host_node| {
                let ext = MediaConnHostExtended::try_from_node_ref(host_node).ok()?;
                Some(MediaConnHost {
                    hostname: ext.hostname,
                    host_type: ext.host_type,
                    fallback_hostname: ext.fallback_hostname,
                })
            })
            .collect();
        hosts.sort_by_key(|h| {
            if h.host_type == HostType::Primary {
                0
            } else {
                1
            }
        });

        Ok(MediaConnResponse {
            auth,
            ttl,
            auth_ttl,
            max_buckets,
            hosts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_debug_redacts_tokens_in_nested_objects() {
        let response = MediaConnResponse {
            auth: "synthetic-auth-secret".into(),
            ttl: 3600,
            auth_ttl: Some(1800),
            max_buckets: Some(12),
            hosts: vec![MediaConnHost::new("cdn.example.com".into())],
        };
        let extended = MediaConnResponseExtended {
            auth: "synthetic-auth-secret".into(),
            ttl: 3600,
            auth_ttl: Some(1800),
            max_buckets: Some(12),
            ip_token: Some("synthetic-ip-secret".into()),
            set_ip_token: Some(1),
            hosts: vec![MediaConnHostExtended::simple(
                "cdn.example.com".into(),
                HostType::Primary,
            )],
        };
        let nested = Some((&response, vec![&extended]));
        for rendered in [format!("{nested:?}"), format!("{nested:#?}")] {
            assert!(!rendered.contains("synthetic-"), "{rendered}");
            assert!(rendered.contains("cdn.example.com"), "{rendered}");
            assert!(rendered.contains("3600"), "{rendered}");
            assert!(rendered.contains("1800"), "{rendered}");
        }
        assert_eq!(response.auth, "synthetic-auth-secret");
        assert_eq!(extended.ip_token.as_deref(), Some("synthetic-ip-secret"));
    }

    #[test]
    fn test_media_conn_spec_build_iq() {
        let spec = MediaConnSpec::new();
        let iq = spec.build_iq();

        assert_eq!(iq.namespace, "w:m");
        assert_eq!(iq.query_type, crate::request::InfoQueryType::Set);
        assert!(iq.content.is_some());

        if let Some(NodeContent::Nodes(nodes)) = &iq.content {
            assert_eq!(nodes.len(), 1);
            assert_eq!(nodes[0].tag, "media_conn");
        } else {
            panic!("Expected NodeContent::Nodes");
        }
    }

    #[test]
    fn test_media_conn_spec_parse_response() {
        let spec = MediaConnSpec::new();

        // Build a mock response
        let response = NodeBuilder::new("iq")
            .attr("type", "result")
            .children([NodeBuilder::new("media_conn")
                .attr("auth", "test-auth-token")
                .attr("ttl", "3600")
                .attr("max_buckets", "4")
                .children([
                    NodeBuilder::new("host")
                        .attr("hostname", "mmg.whatsapp.net")
                        .build(),
                    NodeBuilder::new("host")
                        .attr("hostname", "mmg-fna.whatsapp.net")
                        .build(),
                ])
                .build()])
            .build();

        let result = spec.parse_response(&response.as_node_ref()).unwrap();

        assert_eq!(result.auth, "test-auth-token");
        assert_eq!(result.ttl, 3600);
        assert_eq!(result.max_buckets, Some(4));
        assert_eq!(result.hosts.len(), 2);
        assert_eq!(result.hosts[0].hostname, "mmg.whatsapp.net");
        assert_eq!(result.hosts[1].hostname, "mmg-fna.whatsapp.net");
    }

    #[test]
    fn test_media_conn_spec_parse_response_missing_node() {
        let spec = MediaConnSpec::new();

        let response = NodeBuilder::new("iq").attr("type", "result").build();

        let result = spec.parse_response(&response.as_node_ref());
        assert!(matches!(
            result,
            Err(MediaConnParseError::MissingResponseNode)
        ));
    }

    #[test]
    fn test_media_conn_host_extended_round_trip() {
        let host = MediaConnHostExtended::primary(
            "127.0.0.1:3000".to_string(),
            "127.0.0.1:3000".to_string(),
            "127.0.0.1".to_string(),
            "::1".to_string(),
            vec!["image".to_string(), "video".to_string()],
            vec!["0".to_string()],
        );

        let node = host.clone().into_node();
        assert_eq!(node.tag, "host");

        let parsed = MediaConnHostExtended::try_from_node(&node).unwrap();
        assert_eq!(parsed.hostname, host.hostname);
        assert_eq!(parsed.host_type, HostType::Primary);
        assert_eq!(
            parsed.capabilities,
            MediaHostCapabilities::UploadAndDownload
        );
        assert_eq!(parsed.download_categories.len(), 2);
        assert_eq!(parsed.download_buckets.len(), 1);
    }

    #[test]
    fn test_media_conn_response_extended_round_trip() {
        let hosts = vec![
            MediaConnHostExtended::primary(
                "localhost:3000".to_string(),
                "localhost:3000".to_string(),
                "127.0.0.1".to_string(),
                "::1".to_string(),
                vec!["image".to_string()],
                vec!["0".to_string()],
            ),
            MediaConnHostExtended::simple("localhost:3000".to_string(), HostType::Fallback),
        ];

        let response = MediaConnResponseExtended::mock("test-auth".to_string(), 300, hosts);

        let node = response.clone().into_node();
        assert_eq!(node.tag, "media_conn");

        let parsed = MediaConnResponseExtended::try_from_node(&node).unwrap();
        assert_eq!(parsed.auth, "test-auth");
        assert_eq!(parsed.ttl, 300);
        assert_eq!(parsed.auth_ttl, Some(21600));
        assert_eq!(parsed.max_buckets, Some(12));
        assert_eq!(parsed.ip_token, Some("MOCK_IP_TOKEN".to_string()));
        assert_eq!(parsed.hosts.len(), 2);
        assert_eq!(parsed.hosts[0].host_type, HostType::Primary);
        assert_eq!(parsed.hosts[1].host_type, HostType::Fallback);
    }
}
