use wacore_binary::NodeRef;

use super::{PrimaryLinkError, bounded_text};
use crate::companion_reg::CompanionQrPlatform;
use crate::types::byte_roles::{IdentityKeyBytes, MobileStaticKey, WrappedEphemeralKey};

#[derive(Clone, Copy, crate::WireEnum)]
enum CodeStage {
    #[wire = "companion_hello"]
    Hello,
    #[wire = "companion_finish"]
    Finish,
}

pub struct CompanionCodeHello {
    reference: String,
    wrapped_ephemeral: WrappedEphemeralKey,
    noise_public: MobileStaticKey,
    platform: Option<CompanionQrPlatform>,
    display: Option<String>,
}

impl crate::stats::HeapSize for CompanionCodeHello {
    fn heap_bytes(&self) -> usize {
        self.reference.capacity() + self.display.as_ref().map_or(0, String::capacity)
    }
}

impl CompanionCodeHello {
    pub fn reference(&self) -> &str {
        &self.reference
    }
    pub fn wrapped_ephemeral(&self) -> &WrappedEphemeralKey {
        &self.wrapped_ephemeral
    }
    pub fn noise_public_key(&self) -> &MobileStaticKey {
        &self.noise_public
    }
    pub fn platform(&self) -> Option<CompanionQrPlatform> {
        self.platform
    }
    pub fn display(&self) -> Option<&str> {
        self.display.as_deref()
    }
}

pub struct CompanionCodeFinish {
    reference: String,
    wrapped_bundle: [u8; 156],
    identity: IdentityKeyBytes,
}

impl CompanionCodeFinish {
    pub fn reference(&self) -> &str {
        &self.reference
    }
    pub fn wrapped_bundle(&self) -> &[u8; 156] {
        &self.wrapped_bundle
    }
    pub fn identity_public_key(&self) -> &IdentityKeyBytes {
        &self.identity
    }
}

/// The primary-side stages of the code exchange. These bytes are not authority
/// to link a device until the user-supplied code authenticates the finish.
#[non_exhaustive]
pub enum PrimaryCodeNotification {
    Hello(CompanionCodeHello),
    Finish(CompanionCodeFinish),
}

impl PrimaryCodeNotification {
    pub fn parse(node: &NodeRef<'_>) -> Result<Option<Self>, PrimaryLinkError> {
        if node.tag != "link_code_companion_reg" {
            return Err(PrimaryLinkError::InvalidResponse("code notification tag"));
        }
        let stage = node
            .get_attr("stage")
            .and_then(|value| CodeStage::try_from(value.as_str().as_ref()).ok());
        match stage {
            Some(CodeStage::Hello) => {
                let reference = required_text(node, "link_code_pairing_ref", 4096)?.to_owned();
                let wrapped_ephemeral =
                    required_bytes(node, "link_code_pairing_wrapped_companion_ephemeral_pub")?;
                let noise_public = required_bytes(node, "companion_server_auth_key_pub")?;
                if noise_public == [0; 32] {
                    return Err(PrimaryLinkError::InvalidResponse(
                        "zero companion Noise key",
                    ));
                }
                let platform = optional_bytes(node, "companion_platform_id")?
                    .map(|bytes| {
                        match bytes {
                            [value] => CompanionQrPlatform::from_wire_byte(*value),
                            _ => None,
                        }
                        .ok_or(PrimaryLinkError::InvalidResponse("companion platform"))
                    })
                    .transpose()?;
                let display =
                    optional_text(node, "companion_platform_display", 256)?.map(str::to_owned);
                Ok(Some(Self::Hello(CompanionCodeHello {
                    reference,
                    wrapped_ephemeral: WrappedEphemeralKey::from_bytes(wrapped_ephemeral),
                    noise_public: MobileStaticKey::from_bytes(noise_public),
                    platform,
                    display,
                })))
            }
            Some(CodeStage::Finish) => {
                let reference = required_text(node, "link_code_pairing_ref", 4096)?.to_owned();
                let wrapped_bundle = required_bytes(node, "link_code_pairing_wrapped_key_bundle")?;
                let identity = required_bytes(node, "companion_identity_public")?;
                if identity == [0; 32] {
                    return Err(PrimaryLinkError::InvalidResponse("zero companion identity"));
                }
                Ok(Some(Self::Finish(CompanionCodeFinish {
                    reference,
                    wrapped_bundle,
                    identity: IdentityKeyBytes::from_bytes(identity),
                })))
            }
            _ => Ok(None),
        }
    }
}

fn optional_bytes<'a>(
    node: &'a NodeRef<'_>,
    tag: &str,
) -> Result<Option<&'a [u8]>, PrimaryLinkError> {
    field(node, tag)?
        .map(|child| {
            child
                .content_bytes()
                .ok_or(PrimaryLinkError::InvalidResponse(
                    "code notification field content",
                ))
        })
        .transpose()
}

fn field<'a, 'wire>(
    node: &'a NodeRef<'wire>,
    tag: &str,
) -> Result<Option<&'a NodeRef<'wire>>, PrimaryLinkError> {
    let mut matches = node
        .children()
        .unwrap_or_default()
        .iter()
        .filter(|child| child.tag == tag);
    let first = matches.next();
    if matches.next().is_some() {
        return Err(PrimaryLinkError::InvalidResponse(
            "duplicate code notification field",
        ));
    }
    Ok(first)
}

fn required_bytes<const N: usize>(
    node: &NodeRef<'_>,
    tag: &str,
) -> Result<[u8; N], PrimaryLinkError> {
    optional_bytes(node, tag)?
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(PrimaryLinkError::InvalidResponse(
            "code notification field length",
        ))
}

fn optional_text<'a>(
    node: &'a NodeRef<'_>,
    tag: &str,
    limit: usize,
) -> Result<Option<&'a str>, PrimaryLinkError> {
    field(node, tag)?
        .map(|child| {
            let text = match (child.content_str(), child.content_bytes()) {
                (Some(text), _) => text,
                (_, Some(bytes)) => std::str::from_utf8(bytes)
                    .map_err(|_| PrimaryLinkError::InvalidResponse("code notification text"))?,
                _ => {
                    return Err(PrimaryLinkError::InvalidResponse(
                        "code notification text content",
                    ));
                }
            };
            if !bounded_text(text, limit) {
                return Err(PrimaryLinkError::InvalidResponse(
                    "code notification text bounds",
                ));
            }
            Ok(text)
        })
        .transpose()
}

fn required_text<'a>(
    node: &'a NodeRef<'_>,
    tag: &str,
    limit: usize,
) -> Result<&'a str, PrimaryLinkError> {
    optional_text(node, tag, limit)?.ok_or(PrimaryLinkError::InvalidResponse(
        "missing code notification field",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wacore_binary::{Node, NodeContent, builder::NodeBuilder};

    fn hello() -> Node {
        NodeBuilder::new("link_code_companion_reg")
            .attr("stage", "companion_hello")
            .children([
                NodeBuilder::new("link_code_pairing_ref")
                    .bytes(b"synthetic-code-ref".to_vec())
                    .build(),
                NodeBuilder::new("link_code_pairing_wrapped_companion_ephemeral_pub")
                    .bytes(vec![1; 80])
                    .build(),
                NodeBuilder::new("companion_server_auth_key_pub")
                    .bytes(vec![2; 32])
                    .build(),
                NodeBuilder::new("companion_platform_id")
                    .bytes(b"e".to_vec())
                    .build(),
                NodeBuilder::new("companion_platform_display")
                    .bytes(b"Synthetic phone".to_vec())
                    .build(),
            ])
            .build()
    }

    #[test]
    fn hello_requires_unique_bounded_fields_and_keeps_optional_metadata() {
        let node = hello();
        let Some(PrimaryCodeNotification::Hello(parsed)) =
            PrimaryCodeNotification::parse(&node.as_node_ref()).unwrap()
        else {
            panic!("hello")
        };
        assert_eq!(parsed.reference(), "synthetic-code-ref");
        assert_eq!(parsed.noise_public_key().as_bytes(), &[2; 32]);
        assert_eq!(
            parsed.wrapped_ephemeral(),
            &WrappedEphemeralKey::from_bytes([1; 80])
        );
        assert_eq!(parsed.platform(), Some(CompanionQrPlatform::ANDROID_PHONE));
        assert_eq!(parsed.display(), Some("Synthetic phone"));
        for content in [vec![], vec![1; 79], vec![1; 81]] {
            let mut node = hello();
            let Some(NodeContent::Nodes(children)) = &mut node.content else {
                panic!("children")
            };
            children[1].content = Some(NodeContent::Bytes(content));
            assert!(PrimaryCodeNotification::parse(&node.as_node_ref()).is_err());
        }
        let mut duplicate = hello();
        let Some(NodeContent::Nodes(children)) = &mut duplicate.content else {
            panic!("children")
        };
        children.push(children[0].clone());
        assert!(PrimaryCodeNotification::parse(&duplicate.as_node_ref()).is_err());
    }

    #[test]
    fn finish_rejects_zero_identity_and_bad_bundle_lengths() {
        for (bundle_len, identity, valid) in [
            (156, vec![3; 32], true),
            (155, vec![3; 32], false),
            (157, vec![3; 32], false),
            (156, vec![0; 32], false),
        ] {
            let node = NodeBuilder::new("link_code_companion_reg")
                .attr("stage", "companion_finish")
                .children([
                    NodeBuilder::new("link_code_pairing_ref")
                        .bytes(b"synthetic-code-ref".to_vec())
                        .build(),
                    NodeBuilder::new("link_code_pairing_wrapped_key_bundle")
                        .bytes(vec![1; bundle_len])
                        .build(),
                    NodeBuilder::new("companion_identity_public")
                        .bytes(identity)
                        .build(),
                ])
                .build();
            assert_eq!(
                PrimaryCodeNotification::parse(&node.as_node_ref()).is_ok(),
                valid
            );
        }
    }
}
