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

#[test]
fn failed_cleanup_does_not_trigger_a_followup_without_a_new_notification() {
    let queue = PendingDeviceSync::new();
    let user = Jid::lid("111111111111111");
    let users = HashSet::from([user.clone()]);
    let identity = || (None, 0);
    assert!(queue.retain_cleanup(
        vec![RetainedDeviceCleanup {
            user: user.clone(),
            removals: vec![(7, None)],
            reset: None,
            pending_registry_invalidation: None,
            sender_revision: None,
            in_flight: false,
        }],
        None,
        0,
        identity
    ));
    let (_, epoch, revision) = queue.queued_binding().unwrap();
    for notify in [false, true, false] {
        let taken = queue
            .claim_offline_scoped(None, epoch, revision, Some(&user), identity)
            .unwrap();
        assert_eq!(taken.len(), 1);
        let cleanup = queue.begin_cleanup(&users, None, epoch, revision);
        assert_eq!(cleanup.len(), 1);
        queue.settle_cleanup(&users, cleanup, None, epoch, revision, identity);
        if notify {
            queue.add_offline(&user, None, revision, identity);
        }
        let next = queue
            .requeue_offline(&taken, epoch, revision, identity)
            .unwrap();
        assert_eq!(next.len(), usize::from(notify));
    }
}
