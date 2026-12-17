//! Release signatures: what `hydranos-update` checks beside the SHA-256.
//!
//! The checksum is published by the same step, with the same token, as the
//! archive: whoever can replace one can replace the other. A minisign
//! signature made with a key the release-asset writer does not hold closes
//! that, and the version it names closes the rollback.
//!
//! ⚠ The verifier is written on `ring` (Ed25519), which the tree already
//! carries for the DHT hash, rather than on the `minisign-verify` crate: the
//! build bench is offline and that crate is not in its cache. It reads the
//! minisign file formats, and only the LEGACY (non pre-hashed, "Ed")
//! signature: the release signs with `minisign -S -l`. Swapping in
//! `minisign-verify` later is a change of this one file.

use base64::Engine as _;
use ring::signature::{UnparsedPublicKey, ED25519};
use std::cmp::Ordering;

/// The release public key, the second line of its `.pub` file.
///
/// TODO(release signing): EMPTY until the key is created (a decision of its
/// own). While it is empty nothing here is enforced: the updater keeps
/// checking only the SHA-256 and says so. Once it is filled, an archive
/// without a valid `.minisig` is refused, and so is a release older than the
/// one installed (unless `--force`).
pub const RELEASE_PUBKEY: &str = "";

fn b64(s: &str) -> Result<Vec<u8>, String> {
    base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .map_err(|_| "not base64".to_string())
}

/// (key id, key) of a minisign public key: the whole `.pub` file or just its
/// key line.
fn parse_pubkey(text: &str) -> Result<([u8; 8], [u8; 32]), String> {
    let line = text
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
        .ok_or("the public key is empty")?;
    let raw = b64(line).map_err(|e| format!("public key: {e}"))?;
    if raw.len() != 42 || &raw[..2] != b"Ed" {
        return Err("public key: not a minisign Ed25519 key".into());
    }
    let mut id = [0u8; 8];
    id.copy_from_slice(&raw[2..10]);
    let mut key = [0u8; 32];
    key.copy_from_slice(&raw[10..]);
    Ok((id, key))
}

/// Check `data` against the `.minisig` text with `pubkey`; on success the
/// trusted comment, which the signature also covers.
pub fn verify(pubkey: &str, data: &[u8], minisig: &str) -> Result<String, String> {
    let (key_id, key) = parse_pubkey(pubkey)?;
    let mut lines = minisig.lines();
    let _untrusted = lines.next().filter(|l| l.starts_with("untrusted comment:"));
    let sig_line = lines.next().ok_or("signature file is empty")?;
    let trusted = lines
        .next()
        .and_then(|l| l.strip_prefix("trusted comment: "))
        .ok_or("signature file has no trusted comment")?;
    let global = lines
        .next()
        .ok_or("signature file has no global signature")?;
    let raw = b64(sig_line).map_err(|e| format!("signature: {e}"))?;
    if raw.len() != 74 {
        return Err("signature: wrong length".into());
    }
    match &raw[..2] {
        b"Ed" => {}
        b"ED" => {
            return Err("signature: pre-hashed (ED) signatures are not accepted; \
                        sign the release with `minisign -S -l`"
                .into());
        }
        _ => return Err("signature: unknown algorithm".into()),
    }
    if raw[2..10] != key_id {
        return Err("signature: made by another key".into());
    }
    let pk = UnparsedPublicKey::new(&ED25519, key);
    pk.verify(data, &raw[10..])
        .map_err(|_| "signature: does not match the archive".to_string())?;
    let g = b64(global).map_err(|e| format!("global signature: {e}"))?;
    let mut covered = raw[10..].to_vec();
    covered.extend_from_slice(trusted.as_bytes());
    pk.verify(&covered, &g)
        .map_err(|_| "signature: the trusted comment is not covered".to_string())?;
    Ok(trusted.to_string())
}

/// What the release step writes as the trusted comment of an archive.
pub fn trusted_comment(tag: &str, archive: &str) -> String {
    format!("hydranos {tag} {archive}")
}

/// Authenticate an archive: a valid signature, whose signed comment names
/// THIS release and THIS file, so an older genuine archive cannot be passed
/// off under a newer tag or a newer name.
pub fn authenticate(
    pubkey: &str,
    tag: &str,
    archive: &str,
    data: &[u8],
    minisig: &str,
) -> Result<(), String> {
    let got = verify(pubkey, data, minisig)?;
    let want = trusted_comment(tag, archive);
    if got != want {
        return Err(format!("signature: signed as {got:?}, not as {want:?}"));
    }
    Ok(())
}

fn parts(v: &str) -> (Vec<u64>, Option<String>) {
    let v = v.trim().trim_start_matches('v');
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (v, None),
    };
    (
        core.split('.').map(|n| n.parse().unwrap_or(0)).collect(),
        pre,
    )
}

/// Order of two release versions: dotted numbers, a `-suffix` before the
/// release it precedes.
pub fn compare(a: &str, b: &str) -> Ordering {
    let (an, ap) = parts(a);
    let (bn, bp) = parts(b);
    for i in 0..an.len().max(bn.len()) {
        let o = an.get(i).unwrap_or(&0).cmp(bn.get(i).unwrap_or(&0));
        if o != Ordering::Equal {
            return o;
        }
    }
    match (ap, bp) {
        (None, None) => Ordering::Equal,
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (Some(x), Some(y)) => x.cmp(&y),
    }
}

/// A release older than the installed one is refused unless `force`.
pub fn refuse_rollback(installed: &str, target: &str, force: bool) -> Result<(), String> {
    if !force && compare(target, installed) == Ordering::Less {
        return Err(format!(
            "{target} is older than the installed {installed} -- refusing to go back. \
             To return to it on purpose (after a bad release), run again with --force"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};

    const TAG: &str = "v4.12.0";
    const ARCHIVE: &str = "hydranos-v4.12.0-linux-amd64.tar.gz";

    fn keypair(seed: u8) -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[seed; 32]).unwrap()
    }

    fn enc(b: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(b)
    }

    /// A TEST key. The release key is not in the tree.
    fn pubkey(kp: &Ed25519KeyPair) -> String {
        let mut raw = b"Ed".to_vec();
        raw.extend_from_slice(&[9u8; 8]);
        raw.extend_from_slice(kp.public_key().as_ref());
        format!("untrusted comment: test key\n{}\n", enc(&raw))
    }

    /// What `minisign -S -l -t <comment>` writes.
    fn sign(kp: &Ed25519KeyPair, alg: &[u8], key_id: u8, data: &[u8], comment: &str) -> String {
        let sig = kp.sign(data);
        let mut raw = alg.to_vec();
        raw.extend_from_slice(&[key_id; 8]);
        raw.extend_from_slice(sig.as_ref());
        let mut covered = sig.as_ref().to_vec();
        covered.extend_from_slice(comment.as_bytes());
        let global = kp.sign(&covered);
        format!(
            "untrusted comment: signature from test key\n{}\ntrusted comment: {comment}\n{}\n",
            enc(&raw),
            enc(global.as_ref())
        )
    }

    fn good(kp: &Ed25519KeyPair, data: &[u8]) -> String {
        sign(kp, b"Ed", 9, data, &trusted_comment(TAG, ARCHIVE))
    }

    #[test]
    fn a_signed_archive_is_accepted_and_nothing_else() {
        let kp = keypair(1);
        let pk = pubkey(&kp);
        let data = b"archive bytes";
        let ms = good(&kp, data);
        assert_eq!(authenticate(&pk, TAG, ARCHIVE, data, &ms), Ok(()));
        // The key line alone is accepted too.
        let line = pk.lines().nth(1).unwrap();
        assert_eq!(authenticate(line, TAG, ARCHIVE, data, &ms), Ok(()));
        // An altered archive.
        assert!(authenticate(&pk, TAG, ARCHIVE, b"archive bytez", &ms).is_err());
        // Another key, with the same key id.
        let other = keypair(2);
        let forged = sign(&other, b"Ed", 9, data, &trusted_comment(TAG, ARCHIVE));
        assert!(authenticate(&pk, TAG, ARCHIVE, data, &forged).is_err());
        // The right key under another key id.
        let wrong_id = sign(&kp, b"Ed", 8, data, &trusted_comment(TAG, ARCHIVE));
        assert!(authenticate(&pk, TAG, ARCHIVE, data, &wrong_id).is_err());
        // A pre-hashed signature is not one this verifier can check.
        let hashed = sign(&kp, b"ED", 9, data, &trusted_comment(TAG, ARCHIVE));
        assert!(authenticate(&pk, TAG, ARCHIVE, data, &hashed)
            .unwrap_err()
            .contains("-l"));
        // Not a signature at all.
        assert!(authenticate(&pk, TAG, ARCHIVE, data, "").is_err());
        assert!(authenticate(&pk, TAG, ARCHIVE, data, "garbage").is_err());
    }

    #[test]
    fn an_older_genuine_archive_cannot_pass_as_a_newer_release() {
        let kp = keypair(1);
        let pk = pubkey(&kp);
        let data = b"old archive";
        // Signed for 4.0.0, served under the 4.12.0 tag and name.
        let old = sign(
            &kp,
            b"Ed",
            9,
            data,
            &trusted_comment("v4.0.0", "hydranos-v4.0.0-linux-amd64.tar.gz"),
        );
        assert!(authenticate(&pk, TAG, ARCHIVE, data, &old).is_err());
        // The comment edited after signing: the global signature refuses it.
        let edited = good(&kp, data).replace(
            &trusted_comment(TAG, ARCHIVE),
            &trusted_comment("v4.0.0", ARCHIVE),
        );
        assert!(verify(&pk, data, &edited).is_err());
    }

    #[test]
    fn an_older_release_is_refused_unless_forced() {
        assert!(refuse_rollback("4.12.0", "v4.11.9", false).is_err());
        assert!(refuse_rollback("4.12.0", "v3.0.0", false).is_err());
        assert!(refuse_rollback("4.12.0", "v4.12.0-rc.1", false).is_err());
        assert!(refuse_rollback("4.12.0", "v4.11.9", true).is_ok());
        assert!(refuse_rollback("4.12.0", "v4.12.0", false).is_ok());
        assert!(refuse_rollback("4.12.0", "v4.12.1", false).is_ok());
        assert!(refuse_rollback("4.9.0", "v4.10.0", false).is_ok());
        assert!(refuse_rollback("4.12.0-rc.1", "v4.12.0", false).is_ok());
    }

    #[test]
    fn the_release_key_is_off_until_it_is_filled_in() {
        // Release signing is a decision of its own: until the key exists the
        // constant is empty and the updater keeps its checksum behaviour.
        assert!(RELEASE_PUBKEY.is_empty() || parse_pubkey(RELEASE_PUBKEY).is_ok());
    }
}
