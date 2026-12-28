use super::*;

#[test]
fn recovered_contact_does_not_take_other_work_or_duplicate_an_active_claim() {
    let queue = PendingDeviceSync::new();
    let recovered = Jid::lid("111111111111111");
    let other = Jid::lid("111111111111112");
    let identity = || (None, 0);
    assert!(queue.add_offline(&recovered, None, 0, identity));
    assert!(queue.add_offline(&other, None, 0, identity));
    assert!(!queue.offline_flush_started(7));
    queue.mark_offline_flush_started(7);
    assert!(queue.offline_flush_started(7));
    assert!(!queue.offline_flush_started(8));
    let (_, epoch, revision) = queue.queued_binding().unwrap();
    let late = queue
        .claim_offline_scoped(None, epoch, revision, Some(&recovered), identity)
        .unwrap();
    assert_eq!(late.as_slice(), std::slice::from_ref(&recovered));
    assert!(queue.add_offline(&recovered, None, revision, identity));
    assert!(!queue.add_offline(&recovered, None, revision, identity));
    assert_eq!(
        queue
            .claim_offline_scoped(None, epoch, revision, None, identity)
            .unwrap()
            .as_slice(),
        std::slice::from_ref(&other)
    );
    assert!(
        queue
            .complete_offline_chunk(
                std::slice::from_ref(&other),
                &HashSet::from([other.clone()]),
                epoch,
                revision,
            )
            .is_empty()
    );
    let followups =
        queue.complete_offline_chunk(&late, &HashSet::from([recovered.clone()]), epoch, revision);
    assert_eq!(followups.as_slice(), std::slice::from_ref(&recovered));
    assert_eq!(
        queue
            .claim_offline_scoped(None, epoch, revision, Some(&recovered), identity)
            .unwrap(),
        [recovered]
    );
}

#[test]
fn draining_a_large_offline_set_releases_capacity_while_a_contact_is_claimed() {
    let queue = PendingDeviceSync::new();
    let held = Jid::lid("111111111111111");
    let identity = || (None, 0);
    queue.add_offline(&held, None, 0, identity);
    let (_, epoch, revision) = queue.queued_binding().unwrap();
    queue
        .claim_offline_scoped(None, epoch, revision, Some(&held), identity)
        .unwrap();
    for n in 0..256 {
        queue.add_offline(&Jid::lid(format!("11111111112{n:04}")), None, 0, identity);
    }
    assert!(queue.lock().as_ref().unwrap().offline.capacity() >= 256);
    assert_eq!(
        queue
            .claim_offline_scoped(None, epoch, revision, None, identity)
            .unwrap()
            .len(),
        256
    );
    assert_eq!(queue.lock().as_ref().unwrap().offline.capacity(), 0);
}
