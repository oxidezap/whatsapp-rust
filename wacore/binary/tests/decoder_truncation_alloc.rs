//! Locks bounded pre-allocation in the binary decoder: a truncated `LIST_16`
//! frame claiming up to 65,535 attributes or children must not pre-allocate
//! megabytes before noticing that the input cannot hold them.
//!
//! Single test fn on purpose: the counting allocator is process-global, so a
//! concurrently running sibling test would bleed its allocations into the
//! measurement.

// Host-only allocation-count harness; std's 64-bit atomic is fine (never built
// for embedded targets).
#![allow(clippy::disallowed_types)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};
use wacore_binary::marshal::unmarshal_ref;
use wacore_binary::{BinaryError, NodeStream, token};

struct CountingAlloc;
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn min_alloc_bytes<T>(iterations: u32, mut op: impl FnMut() -> T) -> u64 {
    let mut min_delta = u64::MAX;
    for _ in 0..iterations {
        let before = ALLOC_BYTES.load(Ordering::Relaxed);
        let _ = std::hint::black_box(op());
        let after = ALLOC_BYTES.load(Ordering::Relaxed);
        min_delta = min_delta.min(after - before);
    }
    min_delta
}

#[test]
fn truncated_list16_does_not_preallocate_from_wire_count() {
    // 4-byte node header: LIST_16(65535) => 32,767 attributes, 0 bytes remaining.
    let truncated_attrs = [token::LIST_16, 0xFF, 0xFF, 0x05];
    assert!(matches!(
        unmarshal_ref(&truncated_attrs),
        Err(BinaryError::UnexpectedEof)
    ));
    let attr_bytes = min_alloc_bytes(50, || unmarshal_ref(&truncated_attrs));
    assert_eq!(
        attr_bytes, 0,
        "truncated LIST_16 attribute list must not pre-allocate, allocated {attr_bytes} bytes"
    );

    // Same truncated attribute list with 1 invalid key byte preserves NonStringKey
    // while still avoiding any heap pre-allocation.
    let bad_key_attrs = [token::LIST_16, 0xFF, 0xFF, 0x05, token::LIST_EMPTY];
    assert!(matches!(
        unmarshal_ref(&bad_key_attrs),
        Err(BinaryError::NonStringKey)
    ));
    let bad_key_bytes = min_alloc_bytes(50, || unmarshal_ref(&bad_key_attrs));
    assert_eq!(
        bad_key_bytes, 0,
        "truncated LIST_16 with invalid key must not pre-allocate, allocated {bad_key_bytes} bytes"
    );

    // Partially truncated attribute list: LIST_16(65535) followed by 2 valid
    // attributes (4 bytes) before EOF should reserve for at most 2 entries, not 32,767.
    let partial_attrs = [token::LIST_16, 0xFF, 0xFF, 0x05, 0x05, 0x05, 0x05, 0x05];
    assert!(matches!(
        unmarshal_ref(&partial_attrs),
        Err(BinaryError::UnexpectedEof)
    ));
    let partial_attr_bytes = min_alloc_bytes(50, || unmarshal_ref(&partial_attrs));
    assert!(
        partial_attr_bytes < 1024,
        "partially truncated LIST_16 attribute list over-allocated {partial_attr_bytes} bytes"
    );

    // 6-byte node: LIST_8(2), tag=0x05, content=LIST_16(65535) children, 0 bytes remaining.
    let truncated_children = [token::LIST_8, 2, 0x05, token::LIST_16, 0xFF, 0xFF];
    assert!(matches!(
        unmarshal_ref(&truncated_children),
        Err(BinaryError::UnexpectedEof)
    ));
    let child_bytes = min_alloc_bytes(50, || unmarshal_ref(&truncated_children));
    assert_eq!(
        child_bytes, 0,
        "truncated LIST_16 child list must not pre-allocate, allocated {child_bytes} bytes"
    );

    // Partially truncated child list: LIST_16(65535) followed by 1 valid 3-byte child
    // before EOF should reserve for at most 1 child, not 65,535.
    let partial_children = [
        token::LIST_8,
        2,
        0x05,
        token::LIST_16,
        0xFF,
        0xFF,
        token::LIST_8,
        1,
        0x05,
    ];
    assert!(matches!(
        unmarshal_ref(&partial_children),
        Err(BinaryError::UnexpectedEof)
    ));
    let partial_child_bytes = min_alloc_bytes(50, || unmarshal_ref(&partial_children));
    assert!(
        partial_child_bytes < 1024,
        "partially truncated LIST_16 child list over-allocated {partial_child_bytes} bytes"
    );

    // Streaming path: NodeStream::open() on truncated LIST_16 attributes.
    assert!(matches!(
        NodeStream::from_node_bytes(&truncated_attrs).open(),
        Err(BinaryError::UnexpectedEof)
    ));
    let stream_attr_bytes = min_alloc_bytes(50, || {
        NodeStream::from_node_bytes(&truncated_attrs)
            .open()
            .is_err()
    });
    assert_eq!(
        stream_attr_bytes, 0,
        "NodeStream::open on truncated LIST_16 attributes allocated {stream_attr_bytes} bytes"
    );

    // Streaming path: NodeStream::next_child() on a child with truncated LIST_16 grandchildren.
    let stream_child_frame = [
        token::LIST_8,
        2,
        0x05,
        token::LIST_8,
        1,
        token::LIST_8,
        2,
        0x05,
        token::LIST_16,
        0xFF,
        0xFF,
    ];
    let mut min_next_child = u64::MAX;
    for _ in 0..50 {
        let mut stream = NodeStream::from_node_bytes(&stream_child_frame);
        let opened = stream.open().expect("root head is valid");
        assert!(opened.is_some());
        let before = ALLOC_BYTES.load(Ordering::Relaxed);
        let res = stream.next_child();
        let after = ALLOC_BYTES.load(Ordering::Relaxed);
        assert!(matches!(res, Err(BinaryError::UnexpectedEof)));
        min_next_child = min_next_child.min(after - before);
    }
    assert_eq!(
        min_next_child, 0,
        "NodeStream::next_child on truncated LIST_16 children allocated {min_next_child} bytes"
    );
}
