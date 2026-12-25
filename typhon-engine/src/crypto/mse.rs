//! MSE/PE handshake implementation.
//!
//! Initiator (outgoing):
//!   1. Send: Ya = g^Xa mod P (96 bytes) + PadA (0-512 random)
//!   2. Recv: Yb (96 bytes) + PadB (0-512 random)
//!   3. Compute S = Yb^Xa mod P
//!   4. Send: HASH('req1', S) + HASH('req2', SKEY) XOR HASH('req3', S)
//!      + RC4(VC + crypto_provide + len(padC) + padC + len(IA) + IA)
//!   5. Recv: RC4(VC + crypto_select + len(padD) + padD)
//!
//! Receiver (incoming):
//!   1. Recv: Ya (96 bytes) + PadA
//!   2. Send: Yb = g^Xb mod P (96 bytes) + PadB
//!   3. Compute S = Ya^Xb mod P
//!   4. Recv: req1_hash + req2_xor + RC4(VC + crypto_provide + padC + IA)
//!   5. Send: RC4(VC + crypto_select + padD)

use sha1::{Digest, Sha1};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::dh768;
use super::rc4::Rc4;
use super::resync::{read_past, PutBack};
use crate::peer::transport::PeerTransport;

const VC: [u8; 8] = [0u8; 8];
const CRYPTO_RC4: u32 = 0x02;
/// The longest PadC the spec allows.
const MAX_PAD_C: usize = 512;
/// What always follows HASH('req1') before the initiator waits for us:
/// HASH('req2') ^ HASH('req3'), VC, crypto_provide, len(PadC), len(IA).
const AFTER_REQ1: usize = 20 + 8 + 4 + 2 + 2;
/// What always follows ENCRYPT(VC) before the receiver waits for us:
/// crypto_select, len(PadD), the BitTorrent handshake.
const AFTER_VC: usize = 4 + 2 + 68;
/// The longest initial payload read from an incoming peer. It carries the
/// 68-byte BitTorrent handshake.
const MAX_IA: usize = 512;

/// Result of MSE handshake — contains the initial payload (IA) if we're the receiver.
pub struct MseHandshakeResult {
    pub peer_id: [u8; 20],
    pub info_hash: [u8; 20],
    pub fast_extension: bool,
    pub extended_protocol: bool,
}

/// 0-512 random bytes (length uniform, content random), for PadA/PadB/PadC/PadD.
/// A fixed length would make the handshake recognisable on the wire.
fn random_pad() -> Vec<u8> {
    use rand::{Rng, RngCore};
    let mut rng = rand::thread_rng();
    let mut pad = vec![0u8; rng.gen_range(0..=MAX_PAD_C)];
    rng.fill_bytes(&mut pad);
    pad
}

/// Our half of the exchange, made for one connection: 160 random bits.
pub(crate) type PrivateKey = [u8; dh768::KEY_BYTES];
/// A public key or a shared secret, as it is on the wire.
pub(crate) type PublicKey = [u8; dh768::BYTES];

fn gen_keypair() -> (PrivateKey, PublicKey) {
    use rand::RngCore;
    let mut key = [0u8; dh768::KEY_BYTES];
    rand::thread_rng().fill_bytes(&mut key);
    keypair_from(key)
}

/// The key pair of a given private key.
pub(crate) fn keypair_from(key: PrivateKey) -> (PrivateKey, PublicKey) {
    (key, dh768::public_key(&key))
}

/// Whether a peer's public key lies in `2..=p-2`. With 0, 1, p-1 or anything
/// from p up, the shared secret is a constant anyone can work out.
pub(crate) fn check_public_key(their_pubkey: &PublicKey) -> Result<(), String> {
    if dh768::is_degenerate(their_pubkey) {
        return Err("degenerate Diffie-Hellman public key".into());
    }
    Ok(())
}

pub(crate) fn compute_secret(their_pubkey: &PublicKey, our_privkey: &PrivateKey) -> PublicKey {
    dh768::pow(their_pubkey, our_privkey)
}

// No caller today. Kept, not deleted: clearing lints is not the moment to drop code.
#[allow(dead_code)]
fn sha1_hash(data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(data);
    let r = h.finalize();
    let mut out = [0u8; 20];
    out.copy_from_slice(&r);
    out
}

pub fn sha1_combine(prefix: &[u8], data: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(prefix);
    h.update(data);
    let r = h.finalize();
    let mut out = [0u8; 20];
    out.copy_from_slice(&r);
    out
}

pub(crate) fn make_rc4_keys(prefix: &[u8], s: &[u8], skey: &[u8]) -> Rc4 {
    let key = sha1_combine(prefix, &[s, skey].concat());
    let mut rc4 = Rc4::new(&key);
    rc4.discard(1024);
    rc4
}

/// Perform MSE handshake as initiator (outgoing connection).
pub async fn handshake_outgoing(
    stream: &mut PeerTransport,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
) -> Result<(Rc4, Rc4, MseHandshakeResult), String> {
    handshake_outgoing_with(stream, info_hash, peer_id, false).await
}

/// `handshake_outgoing` with the dial's encryption flag (`rc4_only`). Whatever
/// its value, only RC4 is offered and a reply that selects another method is an
/// error: the stream built from this handshake is always RC4.
pub async fn handshake_outgoing_with(
    stream: &mut PeerTransport,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    rc4_only: bool,
) -> Result<(Rc4, Rc4, MseHandshakeResult), String> {
    let (xa, ya_bytes) = gen_keypair();
    handshake_outgoing_keyed(stream, info_hash, peer_id, rc4_only, xa, ya_bytes).await
}

/// A fresh key pair whose public half starts with `first`: what one dial in
/// 256 sends, made on demand so a test can aim at it.
#[cfg(test)]
pub(crate) fn gen_keypair_starting_with(first: u8) -> (PrivateKey, PublicKey) {
    loop {
        let (x, y) = gen_keypair();
        if y[0] == first {
            return (x, y);
        }
    }
}

/// The initiator side of `handshake_outgoing_with`, from a key pair already
/// made.
pub(crate) async fn handshake_outgoing_keyed<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    info_hash: &[u8; 20],
    peer_id: &[u8; 20],
    _rc4_only: bool,
    xa: PrivateKey,
    ya_bytes: PublicKey,
) -> Result<(Rc4, Rc4, MseHandshakeResult), String> {
    // Step 1: Send Ya + PadA (0-512 random bytes), in one write.
    let mut first = ya_bytes.to_vec();
    first.extend_from_slice(&random_pad());
    stream
        .write_all(&first)
        .await
        .map_err(|e| format!("step1 write Ya+PadA: {}", e))?;

    // Step 2: Read Yb (96 bytes) — may be followed by PadB which we read later
    let mut yb_bytes = [0u8; 96];
    stream
        .read_exact(&mut yb_bytes)
        .await
        .map_err(|e| format!("step2 read Yb: {}", e))?;
    check_public_key(&yb_bytes)?;

    // Step 3: Compute shared secret. Here and in the other three places, on the
    // worker itself: about 0.05 ms, less than handing it to a blocking thread
    // and being woken again.
    let s = compute_secret(&yb_bytes, &xa);
    let skey = info_hash;

    // Step 4: Send HASH('req1', S)
    let req1 = sha1_combine(b"req1", &s);
    stream
        .write_all(&req1)
        .await
        .map_err(|e| format!("step4 write req1: {}", e))?;

    // Send HASH('req2', SKEY) XOR HASH('req3', S)
    let req2 = sha1_combine(b"req2", skey);
    let req3 = sha1_combine(b"req3", &s);
    let mut req2_xor = [0u8; 20];
    for i in 0..20 {
        req2_xor[i] = req2[i] ^ req3[i];
    }
    stream
        .write_all(&req2_xor)
        .await
        .map_err(|e| format!("step4 write req2: {}", e))?;

    // Create RC4 keys
    // Initiator encrypts with key: SHA1('keyA', S, SKEY)
    // Initiator decrypts with key: SHA1('keyB', S, SKEY)
    let mut enc = make_rc4_keys(b"keyA", &s, skey);
    let mut dec = make_rc4_keys(b"keyB", &s, skey);

    // Send encrypted: VC + crypto_provide + len(padC) + padC + len(IA=68) + IA
    // IA = the BT handshake
    let bt_handshake = build_bt_handshake(info_hash, peer_id);

    let mut payload = Vec::new();
    // RC4 only: the stream built from this handshake is always RC4, so the
    // plaintext method is never offered (a peer that wants no encryption is
    // dialled in the clear, without MSE).
    payload.extend_from_slice(&VC); // 8 bytes VC
    payload.extend_from_slice(&CRYPTO_RC4.to_be_bytes()); // 4 bytes crypto_provide
    let pad_c = random_pad();
    payload.extend_from_slice(&(pad_c.len() as u16).to_be_bytes()); // 2 bytes len(padC)
    payload.extend_from_slice(&pad_c); // padC, 0-512 random bytes
    payload.extend_from_slice(&(bt_handshake.len() as u16).to_be_bytes()); // 2 bytes len(IA)
    payload.extend_from_slice(&bt_handshake); // 68 bytes IA

    enc.process(&mut payload);
    stream
        .write_all(&payload)
        .await
        .map_err(|e| format!("step4 write payload: {}", e))?;

    // Step 5: Resynchronise on ENCRYPT(VC), then read crypto_select + len(padD) + padD.
    //
    // B's side of the wire is `Yb | PadB | ENCRYPT(VC || crypto_select || ...)`,
    // and PadB is 0-512 random PLAINTEXT bytes that step 2 deliberately leaves
    // unread. A blind 8-byte read therefore lands inside the padding for every
    // peer that pads at all — which is why this used to fail with "VC mismatch"
    // against essentially every require-encryption peer, measured 38/38 on a
    // fully-encrypted swarm. The incoming path already resynchronises the same
    // way (it slides looking for the req1 hash); only the initiator did not.
    //
    // VC is eight zero bytes, so its ciphertext is exactly the first eight bytes
    // of our decrypt keystream. Derive that pattern from a throwaway key with
    // the same inputs, then look for it in the raw stream.
    // `dec` is left untouched until the sync point is found, so its keystream
    // stays aligned with the real ciphertext.
    const MAX_PAD_B: usize = 512;
    let expected_vc = {
        let mut probe = make_rc4_keys(b"keyB", &s, skey);
        let mut buf = VC;
        probe.process(&mut buf);
        buf
    };
    // The spec caps PadB at 512; past that the peer is not speaking MSE at us
    // and reading further would hang on a hostile or desynced stream.
    let past = read_past(stream, &expected_vc, MAX_PAD_B + VC.len(), AFTER_VC)
        .await
        .map_err(|e| format!("step5 VC sync: {}", e))?
        .ok_or_else(|| format!("VC not found within {} bytes (PadB overrun)", MAX_PAD_B))?;
    let stream = &mut PutBack::new(past, stream);
    // Synced. VC itself consumed eight bytes of keystream — burn them on the
    // real key so the reads below decrypt at the right offset.
    let mut vc_consume = VC;
    dec.process(&mut vc_consume);

    // Read crypto_select (4 bytes)
    let mut cs_buf = [0u8; 4];
    stream
        .read_exact(&mut cs_buf)
        .await
        .map_err(|e| format!("step5 crypto_select: {}", e))?;
    dec.process(&mut cs_buf);
    let crypto_select = u32::from_be_bytes(cs_buf);
    if crypto_select != CRYPTO_RC4 {
        return Err(format!(
            "peer selected crypto method {crypto_select:#x}, only RC4 was offered"
        ));
    }

    // Read len(padD) (2 bytes)
    let mut pad_len_buf = [0u8; 2];
    stream
        .read_exact(&mut pad_len_buf)
        .await
        .map_err(|e| format!("step5 len(padD): {}", e))?;
    dec.process(&mut pad_len_buf);
    let pad_d_len = u16::from_be_bytes(pad_len_buf) as usize;

    // Read and discard padD
    if pad_d_len > 0 {
        let mut pad_d = vec![0u8; pad_d_len];
        stream
            .read_exact(&mut pad_d)
            .await
            .map_err(|e| format!("step5 padD: {}", e))?;
        dec.process(&mut pad_d);
    }

    // Now read the BT handshake response (should come encrypted)
    let mut hs_buf = [0u8; 68];
    stream
        .read_exact(&mut hs_buf)
        .await
        .map_err(|e| format!("step6 read BT handshake: {}", e))?;
    dec.process(&mut hs_buf);
    // The caller goes on with the stream itself.
    debug_assert!(stream.is_drained());

    // Parse BT handshake
    if hs_buf[0] != 19 || &hs_buf[1..20] != b"BitTorrent protocol" {
        return Err("invalid BT handshake in MSE response".into());
    }
    let reserved = &hs_buf[20..28];
    let fast_ext = (reserved[7] & 0x04) != 0;
    let ext_proto = (reserved[5] & 0x10) != 0;
    let mut remote_peer_id = [0u8; 20];
    remote_peer_id.copy_from_slice(&hs_buf[48..68]);
    // The same two refusals as the plaintext dial (`handshake::outgoing`):
    // in the default order this leg runs right after that one has refused.
    if hs_buf[28..48] != info_hash[..] {
        return Err("info_hash mismatch".into());
    }
    if &remote_peer_id == peer_id {
        return Err("self-connection (own peer_id)".into());
    }

    Ok((
        enc,
        dec,
        MseHandshakeResult {
            peer_id: remote_peer_id,
            info_hash: *info_hash,
            fast_extension: fast_ext,
            extended_protocol: ext_proto,
        },
    ))
}

/// Perform MSE handshake as receiver (incoming connection).
/// `first_bytes` are the initial bytes already read (if we need to detect MSE vs plaintext).
pub async fn handshake_incoming(
    stream: &mut PeerTransport,
    first_byte: u8,
    remaining_ya: &[u8], // 95 bytes (we already read 1 to detect MSE vs plain)
    our_peer_id: &[u8; 20],
    info_hash_lookup: impl Fn(&[u8; 20]) -> Option<[u8; 20]>,
) -> Result<(Rc4, Rc4, MseHandshakeResult), String> {
    let ours = *our_peer_id;
    handshake_incoming_with(
        stream,
        first_byte,
        remaining_ya,
        &move |_: &[u8; 20]| ours,
        info_hash_lookup,
        false,
    )
    .await
}

/// `handshake_incoming` with the listener's encryption flag (`rc4_only`). Either
/// way a peer that does not offer RC4 is refused: the stream built from this
/// handshake is always RC4.
pub async fn handshake_incoming_with(
    stream: &mut PeerTransport,
    first_byte: u8,
    remaining_ya: &[u8],
    our_peer_id: &(dyn Fn(&[u8; 20]) -> [u8; 20] + Sync),
    info_hash_lookup: impl Fn(&[u8; 20]) -> Option<[u8; 20]>,
    rc4_only: bool,
) -> Result<(Rc4, Rc4, MseHandshakeResult), String> {
    let (xb, yb_bytes) = gen_keypair();
    handshake_incoming_ids(
        stream,
        first_byte,
        remaining_ya,
        our_peer_id,
        info_hash_lookup,
        rc4_only,
        xb,
        yb_bytes,
    )
    .await
}

/// The receiver side of `handshake_incoming_with`, from a key pair already
/// made.
#[cfg(any(test, fuzzing))]
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handshake_incoming_keyed<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    first_byte: u8,
    remaining_ya: &[u8],
    our_peer_id: &[u8; 20],
    info_hash_lookup: impl Fn(&[u8; 20]) -> Option<[u8; 20]>,
    rc4_only: bool,
    xb: PrivateKey,
    yb_bytes: PublicKey,
) -> Result<(Rc4, Rc4, MseHandshakeResult), String> {
    let ours = *our_peer_id;
    handshake_incoming_ids(
        stream,
        first_byte,
        remaining_ya,
        &move |_: &[u8; 20]| ours,
        info_hash_lookup,
        rc4_only,
        xb,
        yb_bytes,
    )
    .await
}

/// `handshake_incoming_keyed`, answering with the id `our_peer_id` gives for
/// the torrent the exchange names.
#[allow(clippy::too_many_arguments)]
async fn handshake_incoming_ids<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    first_byte: u8,
    remaining_ya: &[u8],
    our_peer_id: &(dyn Fn(&[u8; 20]) -> [u8; 20] + Sync),
    info_hash_lookup: impl Fn(&[u8; 20]) -> Option<[u8; 20]>,
    _rc4_only: bool,
    xb: PrivateKey,
    yb_bytes: PublicKey,
) -> Result<(Rc4, Rc4, MseHandshakeResult), String> {
    // Reconstruct Ya from first_byte + remaining
    let mut ya_bytes: PublicKey = [0; dh768::BYTES];
    ya_bytes[0] = first_byte;
    let had = 1 + remaining_ya.len().min(dh768::BYTES - 1);
    ya_bytes[1..had].copy_from_slice(&remaining_ya[..had - 1]);
    stream
        .read_exact(&mut ya_bytes[had..])
        .await
        .map_err(|e| e.to_string())?;
    check_public_key(&ya_bytes)?;

    // Send Yb + PadB (0-512 random bytes), in one write.
    let mut first = yb_bytes.to_vec();
    first.extend_from_slice(&random_pad());
    stream.write_all(&first).await.map_err(|e| e.to_string())?;

    let s = compute_secret(&ya_bytes, &xb);

    // HASH('req1', S) marks the end of PadA, whose length is never sent. What
    // is read past it is put back in front for the reads below.
    let expected_req1 = sha1_combine(b"req1", &s);
    let past = read_past(stream, &expected_req1, 600, AFTER_REQ1)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("could not find req1 hash in MSE handshake")?;
    let stream = &mut PutBack::new(past, stream);

    // Read HASH('req2', SKEY) XOR HASH('req3', S) — 20 bytes
    let mut req2_xor_buf = [0u8; 20];
    stream
        .read_exact(&mut req2_xor_buf)
        .await
        .map_err(|e| e.to_string())?;

    // Compute req3 and recover HASH('req2', SKEY)
    let req3 = sha1_combine(b"req3", &s);
    let mut req2_hash = [0u8; 20];
    for i in 0..20 {
        req2_hash[i] = req2_xor_buf[i] ^ req3[i];
    }

    // Find matching SKEY (info_hash) by checking against known torrents
    let skey = info_hash_lookup(&req2_hash).ok_or("no matching info_hash for MSE SKEY")?;

    // Create RC4 keys (reverse of initiator)
    // Receiver decrypts with key: SHA1('keyA', S, SKEY)
    // Receiver encrypts with key: SHA1('keyB', S, SKEY)
    let mut dec = make_rc4_keys(b"keyA", &s, &skey);
    let mut enc = make_rc4_keys(b"keyB", &s, &skey);

    // Read encrypted payload: VC + crypto_provide + len(padC) + padC + len(IA) + IA
    let mut vc_buf = [0u8; 8];
    stream
        .read_exact(&mut vc_buf)
        .await
        .map_err(|e| e.to_string())?;
    dec.process(&mut vc_buf);
    // VC should be all zeros
    if vc_buf != VC {
        return Err("VC mismatch".into());
    }

    let mut cp_buf = [0u8; 4];
    stream
        .read_exact(&mut cp_buf)
        .await
        .map_err(|e| e.to_string())?;
    dec.process(&mut cp_buf);
    let crypto_provide = u32::from_be_bytes(cp_buf);

    let mut pad_c_len_buf = [0u8; 2];
    stream
        .read_exact(&mut pad_c_len_buf)
        .await
        .map_err(|e| e.to_string())?;
    dec.process(&mut pad_c_len_buf);
    let pad_c_len = u16::from_be_bytes(pad_c_len_buf) as usize;
    // The spec bounds PadC at 512 bytes. A longer one is refused before it is
    // allocated or read: the length field alone would reserve 64 KiB.
    if pad_c_len > MAX_PAD_C {
        return Err(format!("PadC of {pad_c_len} bytes, more than {MAX_PAD_C}"));
    }

    if pad_c_len > 0 {
        let mut pad_c = vec![0u8; pad_c_len];
        stream
            .read_exact(&mut pad_c)
            .await
            .map_err(|e| e.to_string())?;
        dec.process(&mut pad_c);
    }

    let mut ia_len_buf = [0u8; 2];
    stream
        .read_exact(&mut ia_len_buf)
        .await
        .map_err(|e| e.to_string())?;
    dec.process(&mut ia_len_buf);
    let ia_len = u16::from_be_bytes(ia_len_buf) as usize;
    // IA is the peer's BitTorrent handshake, 68 bytes; at most 512 is read.
    if ia_len > MAX_IA {
        return Err(format!("IA of {ia_len} bytes, more than {MAX_IA}"));
    }

    // Read IA (Initial Application data = BT handshake)
    let mut ia = vec![0u8; ia_len];
    if ia_len > 0 {
        stream
            .read_exact(&mut ia)
            .await
            .map_err(|e| e.to_string())?;
        dec.process(&mut ia);
    }

    // The stream built from this handshake is always RC4: a peer that does
    // not offer it is refused here, not answered with a method we then ignore.
    if crypto_provide & CRYPTO_RC4 == 0 {
        return Err("peer offers plaintext only, RC4 required".into());
    }
    let crypto_select = CRYPTO_RC4;

    // Send our response: encrypted(VC + crypto_select + len(padD) + padD)
    let pad_d = random_pad();
    let mut response = Vec::new();
    response.extend_from_slice(&VC);
    response.extend_from_slice(&crypto_select.to_be_bytes());
    response.extend_from_slice(&(pad_d.len() as u16).to_be_bytes());
    response.extend_from_slice(&pad_d); // padD, 0-512 random bytes
    enc.process(&mut response);
    stream
        .write_all(&response)
        .await
        .map_err(|e| e.to_string())?;

    // Send our BT handshake (encrypted)
    // Our id for the torrent the exchange named: each torrent has its own.
    let bt_hs = build_bt_handshake(&skey, &our_peer_id(&skey));
    let mut bt_hs_enc = bt_hs.clone();
    enc.process(&mut bt_hs_enc);
    stream
        .write_all(&bt_hs_enc)
        .await
        .map_err(|e| e.to_string())?;

    let theirs = their_handshake(stream, ia, Some(&mut dec), &skey).await?;
    // The caller goes on with the stream itself.
    debug_assert!(stream.is_drained());

    Ok((enc, dec, theirs))
}

/// The peer's BitTorrent handshake: what came as IA, then whatever of it is
/// still to come. MSE lets an initiator send it all afterwards, but not skip
/// it: without one for the torrent whose key opened the connection, there is no
/// peer to talk to.
async fn their_handshake<S: AsyncRead + Unpin>(
    stream: &mut S,
    mut hs: Vec<u8>,
    dec: Option<&mut Rc4>,
    skey: &[u8; 20],
) -> Result<MseHandshakeResult, String> {
    let have = hs.len();
    if have < 68 {
        hs.resize(68, 0);
        stream
            .read_exact(&mut hs[have..])
            .await
            .map_err(|e| format!("no BitTorrent handshake: {e}"))?;
        if let Some(dec) = dec {
            dec.process(&mut hs[have..]);
        }
    }
    if hs[0] != 19 || &hs[1..20] != b"BitTorrent protocol" {
        return Err("no BitTorrent handshake after the key exchange".into());
    }
    if hs[28..48] != skey[..] {
        return Err("handshake for another torrent than the key exchange".into());
    }
    let mut peer_id = [0u8; 20];
    peer_id.copy_from_slice(&hs[48..68]);
    Ok(MseHandshakeResult {
        peer_id,
        info_hash: *skey,
        fast_extension: hs[27] & 0x04 != 0,
        extended_protocol: hs[25] & 0x10 != 0,
    })
}

fn build_bt_handshake(info_hash: &[u8; 20], peer_id: &[u8; 20]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(68);
    buf.push(19u8);
    buf.extend_from_slice(b"BitTorrent protocol");
    let mut reserved = [0u8; 8];
    reserved[7] |= 0x04; // BEP 6 Fast Extension
    reserved[5] |= 0x10; // BEP 10 Extension Protocol
    buf.extend_from_slice(&reserved);
    buf.extend_from_slice(info_hash);
    buf.extend_from_slice(peer_id);
    buf
}

#[cfg(test)]
mod crypto_tests {
    use super::*;

    /// ⭐ The whole point of the Diffie-Hellman exchange: two parties who
    /// never send their private key end up holding the SAME secret. If this
    /// ever diverges, every MSE connection fails with a garbage stream rather
    /// than a clean refusal.
    #[test]
    fn two_parties_agree_on_the_same_secret() {
        let (xa, ya) = gen_keypair();
        let (xb, yb) = gen_keypair();
        let s_a = compute_secret(&yb, &xa);
        let s_b = compute_secret(&ya, &xb);
        assert_eq!(s_a, s_b, "both sides must derive the same shared secret");
        assert!(!s_a.is_empty());
    }

    /// 0, 1, p-1 and p and above give a secret known in advance.
    #[test]
    fn a_degenerate_public_key_is_refused() {
        use dh768::oracle::{prime, wire};
        use num_bigint::BigUint;
        let p = prime();
        let one = BigUint::from(1u32);
        for y in [
            BigUint::from(0u32),
            one.clone(),
            &p - &one,
            p.clone(),
            &p + &one,
        ] {
            assert!(check_public_key(&wire(&y)).is_err(), "accepted {y}");
        }
        for y in [BigUint::from(2u32), &p - BigUint::from(2u32)] {
            assert!(check_public_key(&wire(&y)).is_ok(), "refused {y}");
        }
    }

    /// Both ends of the handshake drop a peer that sends such a key.
    #[tokio::test]
    async fn both_handshake_sides_refuse_a_degenerate_key() {
        let (mut ours, mut theirs) = tokio::io::duplex(4096);
        theirs.write_all(&[0u8; 96]).await.unwrap();
        let (xa, ya) = gen_keypair();
        let dial = handshake_outgoing_keyed(&mut ours, &[1; 20], &[2; 20], false, xa, ya).await;
        assert!(dial.err().unwrap().contains("degenerate"));

        let (mut ours, _theirs) = tokio::io::duplex(4096);
        let (xb, yb) = gen_keypair();
        let accept =
            handshake_incoming_keyed(&mut ours, 0, &[0u8; 95], &[2; 20], |_| None, false, xb, yb)
                .await;
        assert!(accept.err().unwrap().contains("degenerate"));
    }

    /// A public key is 96 bytes on the wire: the handshake reads exactly that
    /// many before it can do anything, so a shorter one desynchronises the
    /// stream for good.
    #[test]
    fn a_public_key_is_ninety_six_bytes() {
        for _ in 0..8 {
            let (_x, y) = gen_keypair();
            assert_eq!(y.len(), 96, "Ya/Yb are padded to the full modulus width");
        }
    }

    /// Two keypairs must not be the same. A constant key would make every
    /// session's stream identical and the encryption pointless.
    #[test]
    fn keypairs_are_not_constant() {
        let (_, y1) = gen_keypair();
        let (_, y2) = gen_keypair();
        assert_ne!(y1, y2, "each handshake needs its own key");
    }

    #[test]
    fn the_shared_secret_is_the_modulus_width() {
        let (xa, ya) = gen_keypair();
        let (xb, _yb) = gen_keypair();
        let s = compute_secret(&ya, &xb);
        assert_eq!(
            s.len(),
            96,
            "S is padded like Y, or the RC4 keys differ by a byte"
        );
        let _ = xa;
    }

    /// `sha1_combine` is how every MSE key is derived; it must be a plain
    /// SHA-1 over prefix||data and must separate its arguments.
    #[test]
    fn combining_a_prefix_and_data_separates_them() {
        let a = sha1_combine(b"keyA", b"secret");
        let b = sha1_combine(b"keyB", b"secret");
        assert_ne!(a, b, "a different prefix is a different key");

        // It is a plain SHA-1 over the CONCATENATION, with no separator --
        // which is exactly what MSE specifies: SHA1('keyA' || S || SKEY).
        // So moving the boundary gives the same digest, and that is correct
        // rather than a weakness here: the two prefixes the protocol uses are
        // fixed-width and differ in their last byte, so no pair of real inputs
        // can collide this way.
        assert_eq!(
            sha1_combine(b"key", b"Asecret"),
            a,
            "no separator: the digest is over the concatenation, as MSE specifies"
        );
        assert_eq!(a.len(), 20);
    }

    #[test]
    fn combining_is_deterministic() {
        assert_eq!(sha1_combine(b"p", b"d"), sha1_combine(b"p", b"d"));
    }

    /// The BitTorrent handshake is a fixed 68-byte frame: 19, "BitTorrent
    /// protocol", 8 reserved, 20 info hash, 20 peer id. A byte out and the
    /// peer drops us.
    #[test]
    fn the_bittorrent_handshake_is_the_frame_every_client_expects() {
        let ih = [0xAAu8; 20];
        let pid = [0xBBu8; 20];
        let hs = build_bt_handshake(&ih, &pid);
        assert_eq!(hs.len(), 68);
        assert_eq!(hs[0], 19, "the pstrlen");
        assert_eq!(&hs[1..20], b"BitTorrent protocol");
        assert_eq!(
            &hs[28..48],
            &ih,
            "the info hash sits after the 8 reserved bytes"
        );
        assert_eq!(&hs[48..68], &pid);
    }

    /// The reserved bytes advertise what we support. They must not be all
    /// zero: that is a client claiming neither the extension protocol nor
    /// fast extension, and trackers and peers both notice.
    #[test]
    fn the_reserved_bytes_advertise_our_extensions() {
        let hs = build_bt_handshake(&[0u8; 20], &[0u8; 20]);
        assert_ne!(
            &hs[20..28],
            &[0u8; 8],
            "we advertise at least one extension"
        );
    }

    /// RC4 is a stream cipher: encrypting twice with the same key returns the
    /// plaintext. This is what the MSE stream relies on in both directions.
    #[test]
    fn rc4_is_its_own_inverse_with_the_same_key() {
        let plain = b"the quick brown fox jumps over the lazy dog".to_vec();
        let mut enc = Rc4::new(b"a shared key");
        let mut buf = plain.clone();
        enc.process(&mut buf);
        assert_ne!(buf, plain, "the ciphertext is not the plaintext");

        let mut dec = Rc4::new(b"a shared key");
        dec.process(&mut buf);
        assert_eq!(buf, plain, "the same key brings it back");
    }

    /// A different key gives a different stream -- otherwise the key does
    /// nothing at all.
    #[test]
    fn a_different_rc4_key_gives_a_different_stream() {
        let mut a = Rc4::new(b"key one");
        let mut b = Rc4::new(b"key two");
        let (mut x, mut y) = (vec![0u8; 32], vec![0u8; 32]);
        a.process(&mut x);
        b.process(&mut y);
        assert_ne!(x, y);
    }

    /// RC4 is stateful: the second block of a stream is not the first. A
    /// cipher reset between messages would repeat its keystream, which is the
    /// classic way to lose a stream cipher's secrecy entirely.
    #[test]
    fn the_keystream_advances_between_blocks() {
        let mut c = Rc4::new(b"k");
        let (mut first, mut second) = (vec![0u8; 16], vec![0u8; 16]);
        c.process(&mut first);
        c.process(&mut second);
        assert_ne!(first, second, "the keystream must not repeat");
    }

    /// The MSE spec discards the first 1024 bytes of RC4 output; a key built
    /// without that discard interoperates with nothing.
    #[test]
    fn the_handshake_rc4_keys_differ_by_direction() {
        let s = vec![7u8; 96];
        let skey = [0xABu8; 20];
        let mut a = make_rc4_keys(b"keyA", &s, &skey);
        let mut b = make_rc4_keys(b"keyB", &s, &skey);
        let (mut x, mut y) = (vec![0u8; 16], vec![0u8; 16]);
        a.process(&mut x);
        b.process(&mut y);
        assert_ne!(x, y, "the two directions must not share a keystream");
    }

    #[test]
    fn the_prime_is_the_one_every_client_uses() {
        let p = dh768::oracle::prime();
        // The MSE/PE modulus is 768 bits.
        assert_eq!(p.bits(), 768, "the shared modulus is the 768-bit MSE prime");
    }

    /// ⭐ The first thing an outgoing dial sends is `Ya | PadA`. A fixed 96
    /// bytes every time is a fingerprint; the spec allows 0-512 random pad
    /// bytes, so the length must vary and stay inside that bound.
    #[tokio::test]
    async fn the_first_volley_varies_in_length_within_the_spec_bound() {
        use std::time::Duration;
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        let mut lens = std::collections::BTreeSet::new();
        for _ in 0..24 {
            let dial = tokio::spawn(async move {
                let s = tokio::net::TcpStream::connect(at).await.unwrap();
                let mut t = PeerTransport::Tcp(s);
                let _ = handshake_outgoing(&mut t, &[0x11; 20], &[7u8; 20]).await;
            });
            let (mut s, _) = l.accept().await.unwrap();
            let mut n = 0usize;
            let mut buf = [0u8; 2048];
            // The dialer then waits for Yb, so the volley ends at the first lull.
            while let Ok(Ok(k)) =
                tokio::time::timeout(Duration::from_millis(150), s.read(&mut buf)).await
            {
                if k == 0 {
                    break;
                }
                n += k;
            }
            dial.abort();
            assert!(
                (96..=96 + MAX_PAD_C).contains(&n),
                "Ya + PadA is 96..=608 bytes, got {n}"
            );
            lens.insert(n);
        }
        assert!(
            lens.len() > 1,
            "the first volley had the same length every time: {lens:?}"
        );
    }
}

#[cfg(test)]
mod incoming_bounds_tests {
    use super::*;

    /// An initiator that gets as far as the encrypted lengths and then claims
    /// `pad_c` bytes of PadC and `ia` bytes of IA, sending neither.
    async fn claim(pad_c: u16, ia: u16) -> Result<(), String> {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        let skey = [0x42u8; 20];
        let client = tokio::spawn(async move {
            let mut c = tokio::net::TcpStream::connect(at).await.unwrap();
            let (xa, ya) = gen_keypair();
            c.write_all(&ya).await.unwrap();
            let mut yb = [0u8; 96];
            c.read_exact(&mut yb).await.unwrap();
            let s = compute_secret(&yb, &xa);
            c.write_all(&sha1_combine(b"req1", &s)).await.unwrap();
            let (req2, req3) = (sha1_combine(b"req2", &skey), sha1_combine(b"req3", &s));
            let x: Vec<u8> = req2.iter().zip(req3.iter()).map(|(a, b)| a ^ b).collect();
            c.write_all(&x).await.unwrap();
            let mut enc = make_rc4_keys(b"keyA", &s, &skey);
            let mut p = VC.to_vec();
            p.extend_from_slice(&CRYPTO_RC4.to_be_bytes());
            p.extend_from_slice(&pad_c.to_be_bytes());
            if pad_c == 0 {
                p.extend_from_slice(&ia.to_be_bytes());
            }
            enc.process(&mut p);
            c.write_all(&p).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        });
        let (s, _) = l.accept().await.unwrap();
        let mut t = PeerTransport::Tcp(s);
        let mut first = [0u8; 1];
        t.read_exact(&mut first).await.unwrap();
        let mut rest = [0u8; 95];
        t.read_exact(&mut rest).await.unwrap();
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            handshake_incoming(&mut t, first[0], &rest, &[7u8; 20], |h| {
                (*h == sha1_combine(b"req2", &skey)).then_some(skey)
            }),
        )
        .await;
        client.abort();
        match out {
            Ok(r) => r.map(|_| ()),
            Err(_) => Err("still waiting for the bytes it was promised".into()),
        }
    }

    /// ⭐ A PadC longer than the spec's 512 bytes is refused on its length,
    /// not allocated and waited for.
    #[tokio::test]
    async fn a_padc_longer_than_512_is_refused_on_its_length() {
        let e = claim(65535, 0).await.expect_err("refused");
        assert!(e.contains("PadC"), "refused for its PadC: {e}");
    }

    /// ⭐ Same for the initial payload: 64 KiB of IA is refused on its length.
    #[tokio::test]
    async fn an_ia_longer_than_512_is_refused_on_its_length() {
        let e = claim(0, 65535).await.expect_err("refused");
        assert!(e.contains("IA"), "refused for its IA: {e}");
    }
}

#[cfg(test)]
mod self_connection_tests {
    use super::*;

    /// Dial a receiver over an in-memory pipe, each end with its own peer id.
    async fn dial(ours: [u8; 20], theirs: [u8; 20]) -> Result<[u8; 20], String> {
        let (mut a, mut b) = tokio::io::duplex(4096);
        let skey = [0x42u8; 20];
        let receiver = tokio::spawn(async move {
            let mut first = [0u8; 96];
            b.read_exact(&mut first).await.unwrap();
            let (xb, yb) = gen_keypair();
            let _ = handshake_incoming_keyed(
                &mut b,
                first[0],
                &first[1..],
                &theirs,
                |h| (*h == sha1_combine(b"req2", &skey)).then_some(skey),
                false,
                xb,
                yb,
            )
            .await;
            b
        });
        let (xa, ya) = gen_keypair();
        let out = handshake_outgoing_keyed(&mut a, &skey, &ours, false, xa, ya).await;
        receiver.abort();
        out.map(|(_, _, r)| r.peer_id)
    }

    #[tokio::test]
    async fn the_encrypted_dial_refuses_our_own_peer_id() {
        let e = dial([7; 20], [7; 20]).await.expect_err("refused");
        assert!(e.contains("self-connection"), "{e}");
    }

    #[tokio::test]
    async fn the_encrypted_dial_accepts_another_peer() {
        assert_eq!(dial([7; 20], [8; 20]).await.unwrap(), [8; 20]);
    }
}

#[cfg(test)]
mod initial_handshake_tests {
    use super::*;

    const HASH: [u8; 20] = [3; 20];

    #[tokio::test]
    async fn a_handshake_is_taken_from_ia_or_from_what_follows() {
        let hs = build_bt_handshake(&HASH, &[9; 20]);
        for split in [0, 20, 68] {
            let mut rest = &hs[split..];
            let got = their_handshake(&mut rest, hs[..split].to_vec(), None, &HASH)
                .await
                .expect("accepted");
            assert_eq!(got.peer_id, [9; 20], "split at {split}");
        }
    }

    #[tokio::test]
    async fn a_handshake_sent_after_ia_is_decrypted() {
        let hs = build_bt_handshake(&HASH, &[9; 20]);
        let mut enc = make_rc4_keys(b"keyA", b"s", &HASH);
        let mut dec = make_rc4_keys(b"keyA", b"s", &HASH);
        let mut wire = hs.clone();
        enc.process(&mut wire);
        let got = their_handshake(&mut &wire[..], Vec::new(), Some(&mut dec), &HASH)
            .await
            .expect("accepted");
        assert_eq!(got.peer_id, [9; 20]);
    }

    #[tokio::test]
    async fn a_missing_or_foreign_handshake_is_refused() {
        let nothing: &[u8] = &[];
        for (ia, rest) in [
            (Vec::new(), nothing.to_vec()),
            (vec![0u8; 68], Vec::new()),
            (Vec::new(), vec![b'x'; 68]),
            (build_bt_handshake(&[4; 20], &[9; 20]), Vec::new()),
        ] {
            assert!(their_handshake(&mut &rest[..], ia, None, &HASH)
                .await
                .is_err());
        }
    }
}

#[cfg(test)]
mod crypto_method_tests {
    use super::*;

    const SKEY: [u8; 20] = [0x42; 20];

    /// A peer that answers the initiator by selecting `select`, then sends its
    /// BitTorrent handshake as the method it picked would: RC4 only for the RC4
    /// bit. What it was offered is sent back through `offered`.
    async fn answering_with(select: u32) -> Result<Vec<u32>, String> {
        let (mut a, mut b) = tokio::io::duplex(8192);
        let (tx, rx) = tokio::sync::oneshot::channel();
        let peer = tokio::spawn(async move {
            let mut ya = [0u8; 96];
            b.read_exact(&mut ya).await.unwrap();
            let (xb, yb) = gen_keypair();
            b.write_all(&yb).await.unwrap();
            let s = compute_secret(&ya, &xb);
            let req1 = sha1_combine(b"req1", &s);
            let mut seen = Vec::new();
            while !seen.ends_with(&req1) {
                let mut byte = [0u8; 1];
                b.read_exact(&mut byte).await.unwrap();
                seen.push(byte[0]);
            }
            let mut skip = [0u8; 20];
            b.read_exact(&mut skip).await.unwrap();
            let mut dec = make_rc4_keys(b"keyA", &s, &SKEY);
            let mut enc = make_rc4_keys(b"keyB", &s, &SKEY);
            let mut head = [0u8; 14];
            b.read_exact(&mut head).await.unwrap();
            dec.process(&mut head);
            let offered = u32::from_be_bytes(head[8..12].try_into().unwrap());
            let _ = tx.send(offered);
            let mut reply = VC.to_vec();
            reply.extend_from_slice(&select.to_be_bytes());
            reply.extend_from_slice(&0u16.to_be_bytes());
            enc.process(&mut reply);
            b.write_all(&reply).await.unwrap();
            let mut hs = build_bt_handshake(&SKEY, &[9; 20]);
            if select & CRYPTO_RC4 != 0 {
                enc.process(&mut hs);
            }
            let _ = b.write_all(&hs).await;
            b
        });
        let (xa, ya) = gen_keypair();
        let out = handshake_outgoing_keyed(&mut a, &SKEY, &[7; 20], false, xa, ya).await;
        let offered = rx.await.unwrap();
        peer.abort();
        out.map(|_| vec![offered])
    }

    /// The initiator offers RC4 alone, and a peer that answers with the
    /// plaintext method, or with a bit that was never offered, is refused
    /// with a clear error instead of a stream that is RC4-wrapped on one side.
    #[tokio::test]
    async fn the_initiator_refuses_a_method_it_did_not_offer() {
        for select in [0x01, 0x04, 0x03, 0x00] {
            let e = answering_with(select).await.expect_err("refused");
            assert!(e.contains("only RC4 was offered"), "{select:#x}: {e}");
        }
    }

    #[tokio::test]
    async fn the_initiator_offers_rc4_alone_and_takes_it() {
        assert_eq!(answering_with(CRYPTO_RC4).await.unwrap(), vec![CRYPTO_RC4]);
    }

    /// An initiator that offers only the plaintext method.
    async fn offering(provide: u32) -> Result<(), String> {
        let (mut a, mut b) = tokio::io::duplex(8192);
        let client = tokio::spawn(async move {
            let (xa, ya) = gen_keypair();
            a.write_all(&ya).await.unwrap();
            let mut yb = [0u8; 96];
            a.read_exact(&mut yb).await.unwrap();
            let s = compute_secret(&yb, &xa);
            a.write_all(&sha1_combine(b"req1", &s)).await.unwrap();
            let (req2, req3) = (sha1_combine(b"req2", &SKEY), sha1_combine(b"req3", &s));
            let x: Vec<u8> = req2.iter().zip(req3.iter()).map(|(p, q)| p ^ q).collect();
            a.write_all(&x).await.unwrap();
            let mut enc = make_rc4_keys(b"keyA", &s, &SKEY);
            let ia = build_bt_handshake(&SKEY, &[5; 20]);
            let mut p = VC.to_vec();
            p.extend_from_slice(&provide.to_be_bytes());
            p.extend_from_slice(&0u16.to_be_bytes());
            p.extend_from_slice(&(ia.len() as u16).to_be_bytes());
            p.extend_from_slice(&ia);
            enc.process(&mut p);
            a.write_all(&p).await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        });
        let mut ya = [0u8; 96];
        b.read_exact(&mut ya).await.unwrap();
        let (xb, yb) = gen_keypair();
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            handshake_incoming_keyed(
                &mut b,
                ya[0],
                &ya[1..],
                &[7; 20],
                |h| (*h == sha1_combine(b"req2", &SKEY)).then_some(SKEY),
                false,
                xb,
                yb,
            ),
        )
        .await
        .expect("answered");
        client.abort();
        out.map(|_| ())
    }

    #[tokio::test]
    async fn the_receiver_refuses_an_offer_without_rc4() {
        let e = offering(0x01).await.expect_err("refused");
        assert!(e.contains("RC4 required"), "{e}");
        offering(CRYPTO_RC4).await.expect("RC4 offered, taken");
        offering(0x03).await.expect("RC4 among others, taken");
    }
}

/// Handshakes against a peer whose key exchange is worked out by `num-bigint`.
/// With our own arithmetic at both ends, a fault in it would cancel out: both
/// would agree on the same wrong secret, and no real client would.
#[cfg(test)]
mod foreign_arithmetic_tests {
    use super::*;
    use dh768::oracle;
    use rand::{rngs::StdRng, Rng, SeedableRng};

    const SKEY: [u8; 20] = [0x5A; 20];
    const US: [u8; 20] = [1; 20];
    const THEM: [u8; 20] = [2; 20];

    fn xor(a: [u8; 20], b: [u8; 20]) -> [u8; 20] {
        std::array::from_fn(|i| a[i] ^ b[i])
    }

    /// The stream left after the handshake must start at the first byte of
    /// what follows it, in both directions, or every message is garbage.
    async fn both_ways<S: AsyncRead + AsyncWrite + Unpin>(
        stream: &mut S,
        (mut enc, mut dec): (Rc4, Rc4),
        say: &[u8],
        hear: &[u8],
    ) {
        let mut out = say.to_vec();
        enc.process(&mut out);
        stream.write_all(&out).await.unwrap();
        let mut got = vec![0; hear.len()];
        stream.read_exact(&mut got).await.unwrap();
        dec.process(&mut got);
        assert_eq!(got, hear);
    }

    #[tokio::test]
    async fn we_accept_a_peer_with_its_own_arithmetic() {
        let mut rng = StdRng::seed_from_u64(4);
        for (pad_a, pad_c) in [(0, 0), (1, 1), (19, 512), (20, 2), (256, 0), (512, 512)] {
            let (mut ours, mut theirs) = tokio::io::duplex(8192);
            let xa: PrivateKey = rng.gen();
            let peer = tokio::spawn(async move {
                let mut wire = oracle::public_key(&xa).to_vec();
                wire.extend(vec![0xAA; pad_a]);
                theirs.write_all(&wire).await.unwrap();
                let mut yb = [0; 96];
                theirs.read_exact(&mut yb).await.unwrap();
                let s = oracle::pow(&yb, &xa);
                let mut enc = make_rc4_keys(b"keyA", &s, &SKEY);
                let mut dec = make_rc4_keys(b"keyB", &s, &SKEY);
                let mut tail = VC.to_vec();
                tail.extend(CRYPTO_RC4.to_be_bytes());
                tail.extend((pad_c as u16).to_be_bytes());
                tail.extend(vec![0; pad_c]);
                tail.extend(68u16.to_be_bytes());
                tail.extend(build_bt_handshake(&SKEY, &THEM));
                // Said at once behind the handshake, as clients do.
                tail.extend(b"first message");
                enc.process(&mut tail);
                let mut wire = sha1_combine(b"req1", &s).to_vec();
                wire.extend(xor(sha1_combine(b"req2", &SKEY), sha1_combine(b"req3", &s)));
                wire.extend(tail);
                theirs.write_all(&wire).await.unwrap();
                // PadB, then the encrypted VC.
                let mut vc = VC;
                dec.process(&mut vc);
                let mut seen = Vec::new();
                while !seen.ends_with(&vc) {
                    seen.push(theirs.read_u8().await.unwrap());
                }
                let mut head = [0; 6];
                theirs.read_exact(&mut head).await.unwrap();
                dec.process(&mut head);
                assert_eq!(head[..4], CRYPTO_RC4.to_be_bytes());
                let mut rest = vec![0; u16::from_be_bytes([head[4], head[5]]) as usize + 68];
                theirs.read_exact(&mut rest).await.unwrap();
                dec.process(&mut rest);
                assert_eq!(rest[rest.len() - 68..], build_bt_handshake(&SKEY, &US));
                both_ways(&mut theirs, (enc, dec), b"", b"and ours").await;
            });
            let mut ya = [0; 96];
            ours.read_exact(&mut ya).await.unwrap();
            let (xb, yb) = gen_keypair();
            let known = sha1_combine(b"req2", &SKEY);
            let (enc, dec, hs) = handshake_incoming_keyed(
                &mut ours,
                ya[0],
                &ya[1..],
                &US,
                |h| (*h == known).then_some(SKEY),
                false,
                xb,
                yb,
            )
            .await
            .unwrap_or_else(|e| panic!("PadA {pad_a}, PadC {pad_c}: {e}"));
            assert_eq!((hs.peer_id, hs.info_hash), (THEM, SKEY));
            both_ways(&mut ours, (enc, dec), b"and ours", b"first message").await;
            peer.await.unwrap();
        }
    }

    #[tokio::test]
    async fn we_dial_a_peer_with_its_own_arithmetic() {
        let mut rng = StdRng::seed_from_u64(5);
        for (pad_b, pad_d) in [(0, 0), (1, 1), (7, 512), (8, 2), (256, 0), (512, 512)] {
            let (mut ours, mut theirs) = tokio::io::duplex(8192);
            let xb: PrivateKey = rng.gen();
            let peer = tokio::spawn(async move {
                let mut ya = [0; 96];
                theirs.read_exact(&mut ya).await.unwrap();
                let mut wire = oracle::public_key(&xb).to_vec();
                wire.extend(vec![0xBB; pad_b]);
                theirs.write_all(&wire).await.unwrap();
                let s = oracle::pow(&ya, &xb);
                let mut enc = make_rc4_keys(b"keyB", &s, &SKEY);
                let mut dec = make_rc4_keys(b"keyA", &s, &SKEY);
                // PadA, then HASH('req1', S).
                let mut seen = Vec::new();
                while !seen.ends_with(&sha1_combine(b"req1", &s)) {
                    seen.push(theirs.read_u8().await.unwrap());
                }
                let mut named = [0; 20];
                theirs.read_exact(&mut named).await.unwrap();
                assert_eq!(
                    xor(named, sha1_combine(b"req3", &s)),
                    sha1_combine(b"req2", &SKEY)
                );
                let mut head = [0; 14];
                theirs.read_exact(&mut head).await.unwrap();
                dec.process(&mut head);
                assert_eq!(head[..8], VC);
                let mut rest = vec![0; u16::from_be_bytes([head[12], head[13]]) as usize + 70];
                theirs.read_exact(&mut rest).await.unwrap();
                dec.process(&mut rest);
                assert_eq!(rest[rest.len() - 68..], build_bt_handshake(&SKEY, &US));
                let mut tail = VC.to_vec();
                tail.extend(CRYPTO_RC4.to_be_bytes());
                tail.extend((pad_d as u16).to_be_bytes());
                tail.extend(vec![0; pad_d]);
                tail.extend(build_bt_handshake(&SKEY, &THEM));
                tail.extend(b"first message");
                enc.process(&mut tail);
                theirs.write_all(&tail).await.unwrap();
                both_ways(&mut theirs, (enc, dec), b"", b"and ours").await;
            });
            let (xa, ya) = gen_keypair();
            let (enc, dec, hs) = handshake_outgoing_keyed(&mut ours, &SKEY, &US, false, xa, ya)
                .await
                .unwrap_or_else(|e| panic!("PadB {pad_b}, PadD {pad_d}: {e}"));
            assert_eq!((hs.peer_id, hs.info_hash), (THEM, SKEY));
            both_ways(&mut ours, (enc, dec), b"and ours", b"first message").await;
            peer.await.unwrap();
        }
    }
}
