use divan::black_box;
use wacore_libsignal::engine::{
    CryptoProvider, Engine, InitiatorParameters, KeyPair, RandomSource, RustCrypto,
};

#[global_allocator]
static ALLOC: divan::AllocProfiler = divan::AllocProfiler::system();

fn main() {
    divan::main();
}
struct Fixed;
impl RandomSource for Fixed {
    fn fill(&mut self, out: &mut [u8]) -> wacore_libsignal::engine::Result<()> {
        out.fill(42);
        Ok(())
    }
}
#[divan::bench]
fn agreement(b: divan::Bencher) {
    let public = RustCrypto
        .public_key(&[7; 32])
        .expect("synthetic peer key must produce an X25519 public key");
    b.bench(|| {
        RustCrypto
            .agreement(black_box(&[3; 32]), black_box(&public))
            .expect("synthetic X25519 keys must produce a nonzero shared secret")
    });
}
#[divan::bench]
fn keygen(b: divan::Bencher) {
    b.bench(|| {
        RustCrypto
            .public_key(black_box(&[3; 32]))
            .expect("synthetic private key must produce an X25519 public key")
    });
}

#[divan::bench(args = [false, true])]
fn x3dh_initiator(b: divan::Bencher, one_time: bool) {
    let crypto = RustCrypto;
    let key_pair = |byte| {
        let private = [byte; 32];
        let public = crypto.public_key(&private).expect("fixture public key");
        KeyPair { public, private }
    };
    let remote_identity = key_pair(4);
    let remote_signed_pre_key = key_pair(5).public;
    let mut signed = [0; 33];
    signed[0] = 5;
    signed[1..].copy_from_slice(&remote_signed_pre_key);
    let parameters = InitiatorParameters {
        local_identity: key_pair(1),
        local_registration: 1,
        remote_identity: remote_identity.public,
        remote_registration: 2,
        remote_signed_pre_key,
        remote_signed_pre_key_id: 3,
        remote_signed_pre_key_signature: crypto
            .sign(&remote_identity.private, &signed, &mut Fixed)
            .expect("signed fixture prekey"),
        remote_one_time_pre_key: one_time.then(|| (4, key_pair(6).public)),
        base_key: key_pair(2),
    };
    b.bench_local(|| {
        Engine::new(&crypto, &mut Fixed)
            .initialize_initiator(black_box(&parameters))
            .expect("set up a Signal session")
    });
}
#[divan::bench]
fn sign(b: divan::Bencher) {
    b.bench(|| {
        RustCrypto
            .sign(black_box(&[3; 32]), black_box(&[5; 128]), &mut Fixed)
            .expect("synthetic signing fixture must produce an XEdDSA signature")
    });
}
#[divan::bench]
fn verify(b: divan::Bencher) {
    let public = RustCrypto
        .public_key(&[3; 32])
        .expect("synthetic private key must produce an X25519 public key");
    let signature = RustCrypto
        .sign(&[3; 32], &[5; 128], &mut Fixed)
        .expect("synthetic signing fixture must produce an XEdDSA signature");
    b.bench(|| {
        RustCrypto
            .verify(
                black_box(&public),
                black_box(&[5; 128]),
                black_box(&signature),
            )
            .expect("synthetic XEdDSA signature must verify with its public key")
    });
}

#[divan::bench]
fn sign_prepared(b: divan::Bencher) {
    let private = wacore_libsignal::core::PrivateKey::deserialize(&[3; 32])
        .expect("synthetic private key must have the required 32-byte encoding");
    let prepared = private.prepare_signing_key();
    b.bench(|| {
        prepared
            .calculate_signature_with_random_source(black_box(&[5; 128]), &mut Fixed)
            .expect("prepared synthetic signing key must produce an XEdDSA signature")
    });
}

#[divan::bench]
fn verify_prepared(b: divan::Bencher) {
    let public = RustCrypto
        .public_key(&[3; 32])
        .expect("synthetic private key must produce an X25519 public key");
    let public = wacore_libsignal::core::PublicKey::from_djb_public_key_bytes(&public)
        .expect("synthetic public key must have the required 32-byte encoding");
    let prepared = public
        .prepare_verifying_key()
        .expect("synthetic public key must be a valid point outside the torsion subgroup");
    let signature = RustCrypto
        .sign(&[3; 32], &[5; 128], &mut Fixed)
        .expect("synthetic signing fixture must produce an XEdDSA signature");
    // The second verification fills the key's shifted points; measure later ones.
    for _ in 0..2 {
        assert!(prepared.verify_signature(&[5; 128], &signature));
    }
    b.bench(|| assert!(prepared.verify_signature(black_box(&[5; 128]), black_box(&signature))));
}

type VerificationFixture = (
    wacore_libsignal::core::PreparedVerifyingKey,
    [u8; 32],
    Vec<u8>,
    [u8; 64],
);

fn verification_fixtures() -> Vec<VerificationFixture> {
    [0, 1, 7, 31, 127, 128, 254, 255]
        .into_iter()
        .flat_map(|seed| {
            [0, 1024].into_iter().map(move |len| {
                let public = RustCrypto
                    .public_key(&[seed; 32])
                    .expect("synthetic key generation must succeed");
                let key = wacore_libsignal::core::PublicKey::from_djb_public_key_bytes(&public)
                    .expect("synthetic public key must be 32 bytes");
                let prepared = key
                    .prepare_verifying_key()
                    .expect("synthetic point must be valid");
                let message = vec![seed; len];
                let signature = RustCrypto
                    .sign(&[seed; 32], &message, &mut Fixed)
                    .expect("synthetic signing must succeed");
                // Filled shifted points, as for a cached key that already
                // verified twice.
                for _ in 0..2 {
                    assert!(prepared.verify_signature(&message, &signature));
                }
                (prepared, public, message, signature)
            })
        })
        .collect()
}

#[divan::bench]
fn verify_diverse(b: divan::Bencher) {
    let fixtures = verification_fixtures();
    b.bench(|| {
        for (_, public, message, signature) in &fixtures {
            RustCrypto
                .verify(black_box(public), black_box(message), black_box(signature))
                .expect("synthetic signature must verify");
        }
    });
}

#[divan::bench]
fn verify_prepared_diverse(b: divan::Bencher) {
    let fixtures = verification_fixtures();
    b.bench(|| {
        for (key, _, message, signature) in &fixtures {
            assert!(key.verify_signature(black_box(message), black_box(signature)));
        }
    });
}
