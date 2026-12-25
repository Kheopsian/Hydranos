//! Powers modulo the 768-bit MSE prime, on fixed-size numbers.
//!
//! A connection needs two: our public key `2^x` and the shared secret `Y^x`,
//! `x` being 160 random bits. Montgomery multiplication over twelve 64-bit
//! limbs, on the stack; the tests hold every result against `num-bigint`.
//!
//! Not constant time, and nothing here relies on it: MSE hides traffic from a
//! network that classifies it, the exponent is used for one connection, and the
//! RC4 stream it opens is no protection against an attacker.

use std::sync::LazyLock;

const LIMBS: usize = 12;
/// The width of the prime, and of every key and secret on the wire.
pub(crate) const BYTES: usize = 8 * LIMBS;
/// The length of a private key: 160 bits.
pub(crate) const KEY_BYTES: usize = 20;

/// A number below 2^768, least significant limb first.
type Num = [u64; LIMBS];

/// The 768-bit MSE/PE prime, the same value libtorrent ships as its dh_prime.
/// NOT RFC 2409 / Oakley group 1: the two share a long prefix and differ only in
/// the last 24 hex digits, and *both* are valid 768-bit primes -- so swapping one
/// for the other passes every sanity check and silently breaks every handshake,
/// because S simply stops matching the peer's. Verified against live swarms:
/// with this value Typhon completes MSE with qBittorrent 4.x/5.x and
/// Transmission 4.x; with the Oakley value, zero handshakes succeed.
const P: Num = [
    0x0000000000090563,
    0xF44C42E9A63A3621,
    0xE485B576625E7EC6,
    0x4FE1356D6D51C245,
    0x302B0A6DF25F1437,
    0xEF9519B3CD3A431B,
    0x514A08798E3404DD,
    0x020BBEA63B139B22,
    0x29024E088A67CC74,
    0xC4C6628B80DC1CD1,
    0xC90FDAA22168C234,
    0xFFFFFFFFFFFFFFFF,
];

/// `-1 / P` modulo 2^64: what makes the low limb of a product vanish.
const P_INV: u64 = {
    // Newton: each turn doubles the number of correct low bits, from the 3
    // that any odd number is right on when taken as its own inverse.
    let mut inv = P[0];
    let mut turn = 0;
    while turn < 5 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(P[0].wrapping_mul(inv)));
        turn += 1;
    }
    inv.wrapping_neg()
};

/// 2^768 mod P: the number 1 in Montgomery form.
const ONE: Num = double_times(
    {
        let mut one = [0; LIMBS];
        one[0] = 1;
        one
    },
    768,
);
/// 2^1536 mod P: multiplying by it puts a number in Montgomery form.
const R2: Num = double_times(ONE, 768);

/// `carry * 2^768 + a`, less `P` if that is `P` or more. The input must be
/// below `2 * P`.
#[inline(always)]
const fn reduce(a: Num, carry: u64) -> Num {
    let mut less = [0u64; LIMBS];
    let mut borrow = 0u64;
    let mut i = 0;
    while i < LIMBS {
        let (d, under) = a[i].overflowing_sub(P[i]);
        let (d, under_again) = d.overflowing_sub(borrow);
        less[i] = d;
        borrow = (under | under_again) as u64;
        i += 1;
    }
    // A borrow the carry does not pay for: `a` was already below P.
    if borrow > carry {
        a
    } else {
        less
    }
}

/// `a * 2^times mod P`, for `a` below P.
const fn double_times(mut a: Num, times: usize) -> Num {
    let mut turn = 0;
    while turn < times {
        let mut twice = [0u64; LIMBS];
        let mut carry = 0u64;
        let mut i = 0;
        while i < LIMBS {
            twice[i] = (a[i] << 1) | carry;
            carry = a[i] >> 63;
            i += 1;
        }
        a = reduce(twice, carry);
        turn += 1;
    }
    a
}

/// `a * b / 2^768 mod P`, below P, for any `a` and for `b` below P.
///
/// The bound: what is reduced at the end is `(a * b + m * P) / 2^768` with `a`
/// and `m` below 2^768, so below `b + P`, which is below `2 * P`.
fn mul(a: &Num, b: &Num) -> Num {
    let mut acc = [0u64; LIMBS];
    let mut top = 0u64;
    for &bi in b {
        // acc = (acc + a * bi + m * P) / 2^64, m chosen so that the division
        // is exact. Neither sum below can pass 2^128 - 1: it is at most
        // (2^64 - 1)^2 + 2 * (2^64 - 1).
        let low = acc[0] as u128 + a[0] as u128 * bi as u128;
        let m = (low as u64).wrapping_mul(P_INV);
        let mut carry_a = (low >> 64) as u64;
        let mut carry_p = ((low as u64 as u128 + m as u128 * P[0] as u128) >> 64) as u64;
        for j in 1..LIMBS {
            let sum = acc[j] as u128 + a[j] as u128 * bi as u128 + carry_a as u128;
            carry_a = (sum >> 64) as u64;
            let sum = sum as u64 as u128 + m as u128 * P[j] as u128 + carry_p as u128;
            carry_p = (sum >> 64) as u64;
            acc[j - 1] = sum as u64;
        }
        let sum = top as u128 + carry_a as u128 + carry_p as u128;
        acc[LIMBS - 1] = sum as u64;
        top = (sum >> 64) as u64;
    }
    reduce(acc, top)
}

fn from_bytes(bytes: &[u8; BYTES]) -> Num {
    let mut out = [0; LIMBS];
    for (limb, chunk) in out.iter_mut().zip(bytes.rchunks_exact(8)) {
        *limb = chunk.iter().fold(0, |acc, &b| (acc << 8) | b as u64);
    }
    out
}

/// Out of Montgomery form, as the 96 bytes that go on the wire.
fn to_bytes(a: &Num) -> [u8; BYTES] {
    // a * 1 / 2^768: `a` is below P, so it may stand on either side.
    let mut one = [0; LIMBS];
    one[0] = 1;
    let plain = mul(&one, a);
    let mut out = [0; BYTES];
    for (chunk, limb) in out.rchunks_exact_mut(8).zip(plain) {
        chunk.copy_from_slice(&limb.to_be_bytes());
    }
    out
}

/// The hex digits of a private key, most significant first.
fn digits(key: &[u8; KEY_BYTES]) -> impl DoubleEndedIterator<Item = usize> + '_ {
    key.iter()
        .flat_map(|b| [(b >> 4) as usize, (b & 15) as usize])
}

/// `base^key mod P`, all big-endian. A `base` of P or more is taken modulo P.
pub(super) fn pow(base: &[u8; BYTES], key: &[u8; KEY_BYTES]) -> [u8; BYTES] {
    let base = mul(&from_bytes(base), &R2);
    let mut powers = [ONE; 16];
    for d in 1..16 {
        powers[d] = mul(&powers[d - 1], &base);
    }
    let mut acc = ONE;
    for d in digits(key) {
        for _ in 0..4 {
            acc = mul(&acc, &acc);
        }
        acc = mul(&acc, &powers[d]);
    }
    to_bytes(&acc)
}

/// `2^(d * 16^i)` for each of the 40 hex digits of a key, from the least
/// significant one, and each value `d` it can take. 60 KiB, once per process.
static POWERS_OF_TWO: LazyLock<Vec<[Num; 16]>> = LazyLock::new(|| {
    let mut base = double_times(ONE, 1);
    (0..2 * KEY_BYTES)
        .map(|_| {
            let mut row = [ONE; 16];
            for d in 1..16 {
                row[d] = mul(&row[d - 1], &base);
            }
            base = mul(&row[15], &base);
            row
        })
        .collect()
});

/// `2^key mod P`: the public key of a private key. One multiplication per hex
/// digit, a fifth of what `pow` does.
pub(super) fn public_key(key: &[u8; KEY_BYTES]) -> [u8; BYTES] {
    let mut acc = ONE;
    for (row, d) in POWERS_OF_TWO.iter().zip(digits(key).rev()) {
        acc = mul(&acc, &row[d]);
    }
    to_bytes(&acc)
}

/// Whether a public key is outside `2..=P-2`. With 0, 1, P-1 or anything from P
/// up, the shared secret is a constant anyone can work out.
pub(super) fn is_degenerate(key: &[u8; BYTES]) -> bool {
    let key = from_bytes(key);
    // P is odd: P - 1 only changes the low limb.
    let mut last = P;
    last[0] -= 1;
    let two_or_more = key[0] > 1 || key[1..].iter().any(|&limb| limb != 0);
    !two_or_more || key.iter().rev().ge(last.iter().rev())
}

/// The same calculations by `num-bigint`: another implementation, to hold this
/// one against.
#[cfg(test)]
pub(super) mod oracle {
    use super::{BYTES, KEY_BYTES};
    use num_bigint::BigUint;

    pub(crate) fn prime() -> BigUint {
        let hex = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
                   020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
                   4FE1356D6D51C245E485B576625E7EC6F44C42E9A63A36210000000000090563";
        BigUint::parse_bytes(hex.as_bytes(), 16).unwrap()
    }

    pub(crate) fn wire(n: &BigUint) -> [u8; BYTES] {
        let bytes = n.to_bytes_be();
        let mut out = [0; BYTES];
        out[BYTES - bytes.len()..].copy_from_slice(&bytes);
        out
    }

    pub(crate) fn pow(base: &[u8; BYTES], key: &[u8; KEY_BYTES]) -> [u8; BYTES] {
        let (base, key) = (BigUint::from_bytes_be(base), BigUint::from_bytes_be(key));
        wire(&base.modpow(&key, &prime()))
    }

    pub(crate) fn public_key(key: &[u8; KEY_BYTES]) -> [u8; BYTES] {
        pow(&wire(&BigUint::from(2u32)), key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigUint;
    use rand::{rngs::StdRng, Rng, SeedableRng};

    fn big(n: &Num) -> BigUint {
        n.iter()
            .rev()
            .fold(BigUint::from(0u32), |acc, &limb| (acc << 64) + limb)
    }

    fn num(n: &BigUint) -> Num {
        from_bytes(&oracle::wire(n))
    }

    /// Numbers where a carry or a borrow runs through every limb, or stops at
    /// one: what random numbers hit once in 2^64. All below 2^768, some of P
    /// and above.
    fn awkward() -> Vec<BigUint> {
        let p = oracle::prime();
        let one = BigUint::from(1u32);
        let top: BigUint = (&one << 768) - &one;
        let r: BigUint = (&one << 768) % &p;
        let mut out = vec![top.clone(), r.clone(), &p - &r, &p >> 1, (&p >> 1) + &one];
        for small in 0..4u32 {
            out.push(BigUint::from(small));
            out.push(&p - small);
            out.push(&p + small);
            out.push(&top - small);
        }
        for limb in 0..LIMBS {
            let ones = BigUint::from(u64::MAX) << (64 * limb);
            out.push(&one << (64 * limb));
            out.push(&one << (64 * limb + 63));
            out.push(&top ^ &ones); // one limb of zeros
            out.push(ones); // one limb of ones
            out.push((&one << (64 * limb)) - &one); // ones up to it
            out.push(&p - (&one << (64 * limb)));
        }
        out
    }

    #[test]
    fn the_constants_are_what_they_say() {
        let p = oracle::prime();
        assert_eq!(big(&P), p);
        assert_eq!(P[0].wrapping_mul(P_INV), u64::MAX, "-1 modulo 2^64");
        assert_eq!(big(&ONE), (BigUint::from(1u32) << 768) % &p);
        assert_eq!(big(&R2), (BigUint::from(1u32) << 1536) % &p);
    }

    /// The one operation everything is made of, on every pair of awkward
    /// numbers: exact, and below P, which is what lets it be chained.
    #[test]
    fn mul_is_exact_on_every_pair_of_awkward_numbers() {
        let p = oracle::prime();
        let r = BigUint::from(1u32) << 768;
        let awkward = awkward();
        let mut pairs = 0;
        for a in &awkward {
            for b in awkward.iter().filter(|b| **b < p) {
                let got = big(&mul(&num(a), &num(b)));
                assert!(got < p, "not reduced: {a:x} * {b:x}");
                // got = a * b / R, checked without an inverse of R.
                assert_eq!((&got * &r) % &p, (a * b) % &p, "{a:x} * {b:x}");
                pairs += 1;
            }
        }
        assert!(pairs > 5000, "{pairs} pairs");
    }

    #[test]
    fn mul_is_exact_on_random_numbers() {
        let p = oracle::prime();
        let r = BigUint::from(1u32) << 768;
        let mut rng = StdRng::seed_from_u64(1);
        for _ in 0..20_000 {
            // Limbs of zeros and ones among random ones: far more carries.
            let mut limbs = || -> Num {
                std::array::from_fn(|_| match rng.gen_range(0..4) {
                    0 => 0,
                    1 => u64::MAX,
                    _ => rng.gen(),
                })
            };
            let (a, b) = (big(&limbs()), big(&limbs()) % &p);
            let got = big(&mul(&num(&a), &num(&b)));
            assert!(got < p);
            assert_eq!((&got * &r) % &p, (&a * &b) % &p, "{a:x} * {b:x}");
        }
    }

    /// `reduce` over its whole domain, `0..2P`, at both ends and around P and
    /// 2^768, where the carry comes in.
    #[test]
    fn reduce_subtracts_p_exactly_when_it_must() {
        let p = oracle::prime();
        let r = BigUint::from(1u32) << 768;
        let mut seen = [0; 3];
        for n in awkward().into_iter().flat_map(|n| [n.clone(), n + &p]) {
            if n >= &p * 2u32 {
                continue;
            }
            let carry = u64::from(n >= r);
            seen[if n < p { 0 } else { 1 + carry as usize }] += 1;
            assert_eq!(big(&reduce(num(&(&n % &r)), carry)), &n % &p, "{n:x}");
        }
        assert!(seen.iter().all(|&n| n > 10), "a case not covered: {seen:?}");
    }

    fn awkward_keys() -> Vec<[u8; KEY_BYTES]> {
        let mut out = vec![[0; KEY_BYTES], [0xFF; KEY_BYTES], [0xF0; KEY_BYTES]];
        out.extend([[0x0F; KEY_BYTES], [0x80; KEY_BYTES], [0x01; KEY_BYTES]]);
        for at in 0..KEY_BYTES {
            for byte in [0x01, 0x10, 0xFF] {
                let mut key = [0; KEY_BYTES];
                key[at] = byte;
                out.push(key);
            }
        }
        out
    }

    #[test]
    fn pow_agrees_with_num_bigint() {
        let mut rng = StdRng::seed_from_u64(2);
        let keys = awkward_keys();
        for (i, base) in awkward().iter().enumerate() {
            let base = oracle::wire(base);
            let random: [u8; KEY_BYTES] = rng.gen();
            for key in [keys[i % keys.len()], [0; 20], [0xFF; 20], random] {
                assert_eq!(
                    pow(&base, &key),
                    oracle::pow(&base, &key),
                    "{base:x?} ^ {key:x?}"
                );
            }
        }
        let random: Vec<[u8; KEY_BYTES]> = (0..300).map(|_| rng.gen()).collect();
        for key in keys.into_iter().chain(random) {
            let mut base = [0; BYTES];
            rng.fill(&mut base[..]);
            assert_eq!(
                pow(&base, &key),
                oracle::pow(&base, &key),
                "{base:x?} ^ {key:x?}"
            );
        }
    }

    /// Every entry of the table on its own, then keys that use all its rows.
    #[test]
    fn public_key_agrees_with_num_bigint() {
        for digit in 0..2 * KEY_BYTES {
            for value in 0..16u8 {
                let mut key = [0; KEY_BYTES];
                key[digit / 2] = value << (4 * (1 - digit % 2));
                assert_eq!(public_key(&key), oracle::public_key(&key), "{key:x?}");
            }
        }
        let mut rng = StdRng::seed_from_u64(3);
        for key in awkward_keys()
            .into_iter()
            .chain((0..500).map(|_| rng.gen()))
        {
            assert_eq!(public_key(&key), oracle::public_key(&key), "{key:x?}");
        }
    }

    /// Worked out by Python's `pow`, so that a fault shared with `num-bigint`
    /// would show.
    #[test]
    fn known_answers() {
        fn hex(s: &str) -> Vec<u8> {
            (0..s.len() / 2)
                .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap())
                .collect()
        }
        let a: [u8; KEY_BYTES] = std::array::from_fn(|i| i as u8 + 1);
        let b: [u8; KEY_BYTES] = std::array::from_fn(|i| 0xFF - i as u8);
        let (ya, yb) = (public_key(&a), public_key(&b));
        assert_eq!(
            ya[..],
            hex("\
             96e112dab29e8c5272accb9b17b26887ce54a144a4e3b697c7d159b7a817e556\
             b0918db2b4c658e02a87f7e5fb14b18a553e084cbf3dad2d30f16596ccb982d4\
             06258c61b30c5c1dae2ddc60bdbd48d79896312aad63238c39e1a633821eb693")
        );
        assert_eq!(
            yb[..],
            hex("\
             8f562741c6ccfd456d848c7655bdab6469b509a78f7ec72ed0f2ff5c96364ef6\
             695ad9ba806b565650e08a05802ca8ad739f51dde1f7bf9cd0cceda294784456\
             37743d2dd212526cbc24790f6df3ac88d8b1bc8320af443fe75edb807f3bd7c5")
        );
        let secret = hex("\
             ce17231bfc8346c19ee2aef13b8ba9db4fd4cce722698acfcf175df0c1cda51b\
             d8d8c3239da408d05fe475e31fdc2a5401955a4270c5e5fcb9d8317f0e5c74ba\
             78325b9d2c6a8bf5dc67465d64d771980757300a65cdaed7bb2172eb594d5171");
        assert_eq!(pow(&yb, &a)[..], secret);
        assert_eq!(pow(&ya, &b)[..], secret);
    }

    #[test]
    fn a_degenerate_key_is_one_outside_2_to_p_minus_2() {
        let p = oracle::prime();
        let (two, last) = (BigUint::from(2u32), &p - 2u32);
        let mut seen = [0; 2];
        for key in awkward() {
            let expected = key < two || key > last;
            seen[expected as usize] += 1;
            assert_eq!(is_degenerate(&oracle::wire(&key)), expected, "{key:x}");
        }
        assert!(seen.iter().all(|&n| n > 5), "{seen:?}");
    }
}
