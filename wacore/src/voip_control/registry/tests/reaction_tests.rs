use super::*;

#[test]
fn reaction_enqueue_rejects_direct_calls_and_oversized_payloads() {
    let reg = CallRegistry::new();
    let generation = reg.insert(session("GROUP-CALL"));
    let (tx, rx) = async_channel::bounded(2);
    reg.set_group_control_sender("GROUP-CALL", generation, Some(4), tx);
    assert!(!reg.send_group_reaction_if_current("GROUP-CALL", generation, "👍".to_string(),));

    assert_eq!(
        reg.apply_group_update(group_update(1)),
        GroupStateApply::Applied
    );
    assert!(reg.send_group_reaction_if_current("GROUP-CALL", generation, "👍".to_string(),));
    assert!(matches!(
        rx.try_recv(),
        Ok(GroupControl::Reaction(emoji)) if emoji == "👍"
    ));
    assert!(!reg.send_group_reaction_if_current("GROUP-CALL", generation, "x".repeat(257),));
}

#[test]
fn direct_reaction_enqueue_allows_direct_calls_and_rejects_oversized_or_stale() {
    let reg = CallRegistry::new();
    let generation = reg.insert(session("DIRECT-CALL"));
    let (tx, rx) = async_channel::bounded(2);
    reg.set_group_control_sender("DIRECT-CALL", generation, Some(4), tx);

    assert!(!reg.send_reaction_if_current("DIRECT-CALL", generation + 1, "👍".to_string()));
    assert!(!reg.send_reaction_if_current("DIRECT-CALL", generation, "x".repeat(257)));
    assert!(reg.send_reaction_if_current("DIRECT-CALL", generation, "❤️".to_string()));
    assert!(matches!(
        rx.try_recv(),
        Ok(GroupControl::Reaction(emoji)) if emoji == "❤️"
    ));
}
