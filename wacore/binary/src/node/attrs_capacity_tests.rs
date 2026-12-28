use super::*;

#[test]
fn node_ref_tag_accessor_handles_borrowed_and_owned_tags() {
    let borrowed = NodeRef::new(NodeStr::Borrowed("body"), AttrsRef::Empty, None);
    let owned = NodeRef::new(NodeStr::Owned("body".into()), AttrsRef::Empty, None);
    assert_eq!(borrowed.tag(), "body");
    assert_eq!(owned.tag(), "body");
}

fn node_with(n: usize) -> Node {
    const KEYS: [&str; 8] = ["to", "id", "type", "t", "edit", "phash", "count", "offline"];
    let mut attrs = Attrs::new();
    for (i, key) in KEYS.iter().take(n).enumerate() {
        attrs.push(
            Cow::Borrowed(*key),
            NodeValue::String(format!("v{i}").into()),
        );
    }
    Node::new("message", attrs, Some(NodeContent::String("body".into())))
}

/// Capacity is invisible to the wire: every attribute count decodes back to
/// what it was encoded from, on both sides of the inline/heap transition.
#[test]
fn every_attribute_count_survives_a_round_trip() {
    for n in 0..=8 {
        let node = node_with(n);
        let bytes = crate::marshal::marshal(&node).unwrap();
        let decoded = crate::marshal::unmarshal_ref(&bytes[1..])
            .unwrap()
            .to_owned();
        assert_eq!(decoded, node, "{n} attributes did not round-trip");
    }
}

/// The inline/heap boundary, where an off-by-one in the capacity hides.
#[test]
fn the_inline_boundary_is_where_the_declaration_says_it_is() {
    assert!(!node_with(3).attrs.0.spilled(), "3 attrs must stay inline");
    assert!(node_with(4).attrs.0.spilled(), "4 attrs must spill");
}
