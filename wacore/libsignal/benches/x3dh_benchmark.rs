//! Signal initiator setup with and without a one-time prekey.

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
        remote_kyber_pre_key: None,
        base_key: key_pair(2),
    };
    b.bench_local(|| {
        Engine::new(&crypto, &mut Fixed)
            .initialize_initiator(black_box(&parameters))
            .expect("set up a Signal session")
    });
}
