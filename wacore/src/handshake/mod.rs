// Re-export everything from wacore-noise
pub use wacore_noise::{
    EdgeRoutingError, HandshakeError, HandshakeResult as Result, HandshakeUtils,
    IkAwaitingServerHello, IkFallbackInputs, IkHandshakeOutcome, IkHandshakeState,
    IkKemFsAwaitingServerHello, IkKemFsFallbackInputs, IkKemFsHandshakeState,
    IkKemFsServerHelloOutcome, IkServerHelloOutcome, MAX_EDGE_ROUTING_LEN, MLKEM512_CIPHERTEXT_LEN,
    MLKEM512_PUBLIC_KEY_LEN, MLKEM512_SHARED_SECRET_LEN, NoiseCertPolicy, NoiseCipher, NoiseError,
    NoiseHandshake, PQ_SERVER_HELLO_TLV_PREFIX_LEN, VerifiedServerCertChain, WA_CERT_PUB_KEY,
    XxClientFinish, XxFallbackHandshakeState, XxHandshakeOutcome, XxHandshakeState,
    XxKemFsClientFinish, XxKemFsFallbackHandshakeState, XxKemFsHandshakeOutcome,
    XxKemFsHandshakeState, build_edge_routing_preintro, build_handshake_header,
    decode_pq_ik_server_ciphertext_tlv, encode_pq_ik_client_ciphertext_tlv,
    encode_pq_ik_client_ephemeral_tlv, generate_iv, parse_pq_server_hello_payload,
};

pub mod runner;
pub use runner::{
    HandshakeError as HandshakeExecutionError, HandshakePattern, HandshakeSuccess,
    PqHandshakeSuccess, PqResumptionCredentials, recv_frame, run_ik_handshake,
    run_ikkem_fs_handshake, run_xx_handshake, run_xxkem_fs_handshake, select_pattern,
    send_first_handshake_message,
};
