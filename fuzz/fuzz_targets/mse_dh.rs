#![no_main]
use libfuzzer_sys::fuzz_target;
use num_bigint::BigUint;
use std::sync::OnceLock;
use typhon_engine::fuzz_api::{mse_public, mse_refuses, mse_secret};

// The arithmetic of the MSE key exchange, held against num-bigint.
//
//   bytes 0..20    our private key
//   bytes 20..116  the peer's public key, any 96 bytes: P and above too
fn prime() -> &'static BigUint {
    static P: OnceLock<BigUint> = OnceLock::new();
    P.get_or_init(|| {
        let hex = b"FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
                    020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
                    4FE1356D6D51C245E485B576625E7EC6F44C42E9A63A36210000000000090563";
        BigUint::parse_bytes(hex, 16).expect("hex")
    })
}

fn pow(base: &BigUint, key: &[u8; 20]) -> Vec<u8> {
    let bytes = base
        .modpow(&BigUint::from_bytes_be(key), prime())
        .to_bytes_be();
    let mut out = vec![0; 96 - bytes.len()];
    out.extend(bytes);
    out
}

fuzz_target!(|data: &[u8]| {
    let Some((key, theirs)) = data.split_first_chunk::<20>() else {
        return;
    };
    let Some(theirs) = theirs.get(..96) else {
        return;
    };
    let y = BigUint::from_bytes_be(theirs);
    let two = BigUint::from(2u32);
    assert_eq!(mse_public(key), pow(&two, key), "public key");
    assert_eq!(mse_secret(theirs, key), pow(&y, key), "shared secret");
    assert_eq!(mse_refuses(theirs), y < two || y > prime() - &two);
});
