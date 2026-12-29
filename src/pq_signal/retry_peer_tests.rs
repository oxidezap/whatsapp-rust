use crate::test_utils::create_test_client;
use wacore_binary::Jid;

#[tokio::test]
async fn retry_peer_compares_own_ids_in_their_namespace() {
    let client = create_test_client().await;
    client
        .persistence_manager
        .modify_device(|d| {
            d.pn = Some("5511999999999@s.whatsapp.net".parse().unwrap());
            d.lid = Some("100000000000001@lid".parse().unwrap());
        })
        .await;
    let is_peer = |jid: &str| client.is_pq_retry_peer(&jid.parse::<Jid>().unwrap());

    for own in [
        "5511999999999@s.whatsapp.net",
        "5511999999999:3@s.whatsapp.net",
        "100000000000001@lid",
        "100000000000001:3@lid",
    ] {
        assert!(!is_peer(own), "{own} is this account");
    }
    // A LID with our phone number's digits, and a phone number with our LID's
    // digits, are other accounts.
    for peer in [
        "5511999999999@lid",
        "100000000000001@s.whatsapp.net",
        "5511888888888@s.whatsapp.net",
    ] {
        assert!(is_peer(peer), "{peer} is a peer");
    }
}
