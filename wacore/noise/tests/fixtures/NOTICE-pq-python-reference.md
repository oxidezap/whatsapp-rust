# Pinned Python reference evidence for PQ Noise fixtures

## Source

The two binary fixtures in this directory were recorded offline from the
Python implementation at commit
`ba633d6a90aef55a86c59106e7f5099a77d9a4ac` of
`WhatsappWiki/whatsapp-noiseprotocol`. The files used from that commit are
`noise/whatsapp/pq_fs.py`, `noise/state.py` and `noise/whatsapp/wire.py`.
That commit covers `IKkem-FS` resume and `XXkem-FSfallback`. It does not
cover standalone `XXkem-FS`.

Fixture SHA-256 values are
`8add7adfca2ce791346bf158cb1eb1b613aa570c265aa4410b44e4e8bcb7b00b` for
`pq_ikkem_fs_python_ref.bin` and
`54327d3c1a76af273b4bc83a06fdd86887b6a61e637e0cc570f6081bb0721638` for
`pq_xxkem_fs_fallback_python_ref.bin`.

## Fixture format

Each file is a sequence of sections prefixed with a four byte big endian
length. The IK file sections in order are client static private key,
client ephemeral private key, server static private key, server ephemeral
private key, server static public key, server ML-KEM-512 public key,
server ML-KEM-512 private key, client ephemeral ML-KEM-512 private key,
client ephemeral ML-KEM-512 public key, recorded ClientHello, recorded
ServerHello, expected client transport ciphertext and server transport
ciphertext. The fallback file sections in order are client static private
key, client ephemeral private key, server static private key, server
ephemeral private key, server static public key, server ML-KEM-512 public
key, server ML-KEM-512 private key and recorded ServerHello. All keys are
fictitious. X25519 private keys are fixed byte ranges and ML-KEM-512 key
pairs were generated once for recording and stored in the fixtures.

## Generation and checks before recording

Generation ran offline with Python 3.14, cryptography 51.0.1 and pqcrypto
1.0.0. The reference setup pins pqcrypto 0.3.4 and no wheel for that
version exists for this Python. The generator mapped the old names
`generate_keypair`, `encrypt` and `decrypt` to the 1.0.0 names `keygen`,
`encaps` and `decaps` in the generator only. Reference logic at the pinned
commit was not modified.

For IKkem-FS the recorded ClientHello came from the reference
`PqFsHandshake.client_hello` with a fixed fictitious ephemeral key. A
Python responder built on the reference `SymmetricState` produced the
ServerHello and transport ciphertexts, and the reference client accepted
that ServerHello and completed a transport round trip with it.

For XXkem-FSfallback a Python responder produced the recorded ServerHello
following the reference `_fallback` order. The reference client consumed
it and produced a ClientFinish, and the Python responder decrypted that
ClientFinish and completed a transport round trip. Certificate checking
in that generation run used a structural leaf binding check only. The
fictitious chain carries zero signatures, so it cannot evidence WA root
signature verification. The Rust fallback test therefore uses
`DangerSkipCertChainVerify` for the same reason the existing PQ tests do.

## Live Rust and Python cross-check

A temporary harness that was removed after use ran the production Rust IK
client against the Python responder and back. The Rust ClientHello was
consumed by the Python responder, the Rust client accepted the Python
ServerHello and both transport ciphertexts matched. The same harness ran
the Rust fallback path with stale cached keys. The Python responder
produced the fallback ServerHello, the Rust client produced ClientFinish,
and the Python responder decapsulated its ciphertext, decrypted the
payload and matched both transport ciphertexts. Keys in that run were
generated per run, so it has no fixed hashes to record.

## Limits

Standalone `XXkem-FS` has no transcript vector here because the pinned
reference does not implement it. Only its protocol name hash is pinned,
computed from the Noise specification rule with hashlib. These fixtures
show that the Rust IKkem-FS and XXkem-FSfallback code follows the pinned
Python client transcript order for fictitious keys offline. They do not
prove Android standalone XXkem-FS order, and no live target was contacted
for this evidence.
